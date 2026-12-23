// SPDX-License-Identifier: AGPL-3.0-only
//! The host menu the client runs itself (`Capability::VIEW_MENUS`,
//! `crate::host_menus`): the open page ([`zydra_proto::menus::Drawn`])
//! drawn by the code that draws the guest's overlay panel, as if it were
//! one, over the scene's panels and under the toasts and the hover
//! ([`super::render_with_menu`]): the classic panel
//! ([`super::panels::draw_panel`]), or under Cosmoja the Zydra menu's
//! drop-down from its model ([`super::dropdown`]), under the panel id
//! [`PANEL`], which no scene panel has. Its marks name the tree's images,
//! which the painter takes from the menus (`paint::MenuLayer`), not the
//! scene's. The typed filter, which the guest's own menus do not have,
//! shows `/` first with the caret after it: atop the drop-down, or in the
//! classic panel's last row, where its key hints were.

use zydra_proto::menus::Drawn;
use zydra_proto::scene::Panel;

use super::{Colors, View, dropdown, panels, place_cursor, text};
use crate::frame::{Cell, Frame};

/// The local menu's panel id in the frame (hits, marks, panels).
pub const PANEL: u32 = u32::MAX - 1;

/// Draws `menu` into `frame`, giving its panel the id [`PANEL`].
pub fn draw(frame: &mut Frame, view: &View, colors: &Colors, menu: &mut Drawn) {
    menu.panel.id = PANEL;
    let detail = menu.detail.as_ref();
    let typed = (menu.filtering || !menu.filter.is_empty()).then(|| format!("/{}", menu.filter));
    let dropped = menu.model.as_ref().is_some_and(|model| {
        dropdown::drops(view, &menu.panel, model) && dropdown::draw(frame, view, colors, &menu.panel, model, detail, typed.as_deref())
    });
    if !dropped {
        panels::draw_panel(frame, colors, &menu.panel, detail, view.phone, view.painted);
        if let Some(typed) = &typed {
            filter_row(frame, colors, &menu.panel, typed);
        }
    }
}

/// `typed` over the classic panel's last row (the key hints'), from the
/// items' column, the hints' chips gone.
fn filter_row(frame: &mut Frame, colors: &Colors, panel: &Panel, typed: &str) {
    let rect = panel.rect;
    let Some(height) = rect.height.checked_sub(1) else { return };
    let row = rect.top + i32::from(height);
    let Some(ground) = frame.cell(rect.left, row).map(|cell| cell.bg) else { return };
    frame.fill(zydra_proto::Rect { top: row, height: 1, ..rect }, &Cell::blank(colors.foreground, ground));
    frame.marks.retain(|mark| mark.panel != panel.id || row < mark.cells.top || row >= mark.cells.top + i32::from(mark.cells.height));
    let left = rect.left + panel.targets.iter().map(|target| target.rect.left).min().unwrap_or(1).max(0);
    let room = (rect.left + i32::from(rect.width) - left - 1).max(0) as u16;
    let used = text(frame, typed, left, row, room, colors.foreground, ground, 0);
    frame.cursor = place_cursor(frame, left + i32::from(used), row);
}

#[cfg(test)]
mod tests;
