// SPDX-License-Identifier: AGPL-3.0-only
//! The empty workspace's placeholder under Tiling, as the guest's desktop
//! draws it over SSH (`ui.rs` `empty_hint`, `compositor/placeholder.rs`):
//! the window-sized slot a new app would take, filled a little lighter
//! than the canvas, its dashed border moving round, and the launcher's
//! keys in the middle. The renderer fills the slot and writes the hint
//! ([`super::tiling`]); the Kitty tier's painter draws the moving border.

use zydra_desktop_paint::cells::CellRow;
use zydra_desktop_paint::palette::Colors;
use zydra_desktop_paint::status::{FooterColors, launcher_hint};
use zydra_layout::{AppSize, Viewport};
use zydra_proto::cosmoja::LayoutMode;
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Mode, Window, corner_bits};
use zydra_proto::{Rect, Screen};

use super::slide::Slides;

/// The launcher's keys the hint shows: the desktop's default chord, as the
/// status bar's hint.
const LAUNCHER_KEYS: [&str; 2] = ["alt", "p"];

/// The terminal as desktop-paint and the layout take it: whole cells of the
/// size it reported (the guest's 8x16 when it said none).
pub fn app_size(screen: Screen) -> AppSize {
    let (width, height) = if screen.cell_width == 0 || screen.cell_height == 0 { (8, 16) } else { (u32::from(screen.cell_width), u32::from(screen.cell_height)) };
    AppSize {
        cols: screen.cols,
        rows: screen.rows,
        pixel_width: (u32::from(screen.cols) * width).min(u32::from(u16::MAX)) as u16,
        pixel_height: (u32::from(screen.rows) * height).min(u32::from(u16::MAX)) as u16,
    }
}

/// The slot, in screen cells, while the active workspace row holds no
/// window: where a new app in it would go, moving with the windows of the
/// row the view comes from (`slides`). None under Cosmoja, the overview or
/// the recording, or on a screen too small for it.
pub fn slot(mirror: &Mirror, slides: &Slides) -> Option<Rect> {
    let scene = mirror.scene()?;
    let rich = mirror.rich()?;
    if rich.overview.is_some() || rich.mode != Mode::Live || mirror.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA) {
        return None;
    }
    if scene.windows.iter().any(|window| window.place.workspace == scene.active_workspace) {
        return None;
    }
    let size = app_size(scene.screen);
    let viewport = Viewport::for_rows(scene.workspaces.len().max(1), size, boxy(&scene.windows));
    if viewport.cols < 4 || viewport.rows < 3 {
        return None;
    }
    let slot = viewport.row_slot(scene.active_workspace as usize);
    // A row change moves every window by the same amount: the slot comes
    // in with them.
    let (dx, dy) = scene.windows.first().map_or((0, 0), |window| slides.offset(window.handle));
    let left = i32::try_from(slot.left).ok()? - rich.camera.x + dx;
    let top = i32::try_from(slot.top).ok()? - rich.camera.y + dy;
    let rect = Rect { left, top, width: slot.width, height: slot.height };
    let area_rows = i32::from(scene.screen.rows.saturating_sub(1));
    let shows = rect.left < i32::from(scene.screen.cols) && rect.left + i32::from(rect.width) > 0 && rect.top < area_rows && rect.top + i32::from(rect.height) > 0;
    shows.then_some(rect)
}

/// Whether the scene's Tiling tiles are Boxy: the scene says it only
/// through each tile's frame (`corner_bits::DRAW_*`, which every Boxy tile
/// has at least one of). A desktop with no window yet reads as rounded;
/// its one row sits at the camera's origin either way.
fn boxy(windows: &[Window]) -> bool {
    const DRAWN: u8 = corner_bits::DRAW_LEFT | corner_bits::DRAW_TOP | corner_bits::DRAW_RIGHT | corner_bits::DRAW_BOTTOM;
    windows.iter().filter_map(|window| window.place.chrome.as_ref()).any(|chrome| chrome.corners & DRAWN != 0)
}

/// The hint in the slot's middle: the launcher's keys and what they do.
pub fn hint(theme: &Colors) -> CellRow {
    launcher_hint(&LAUNCHER_KEYS, &FooterColors::new(theme))
}
