// SPDX-License-Identifier: AGPL-3.0-only
//! `--plain` (plan decision 1): the focused pane alone, full screen, as
//! plain terminal text with the terminal's cursor on the pane's cursor; no
//! chrome but one status row. Open panels (a menu, a dialog) and
//! notifications appear as text lines between the pane and the status
//! row, a panel's targets still clickable there. A screen reader reads it
//! row by row with nothing else in the way.

use zydra_proto::Rect;
use zydra_proto::scene::PanelKind;

use super::notifications::clean;
use super::{Colors, View, content, draw_row, fit, text, width};
use crate::frame::{Cell, Frame, Hit};

/// The hint at the status row's end.
const MENU_HINT: &str = "Alt+Shift+Z: menu";

pub fn draw(frame: &mut Frame, view: &View, colors: &Colors) {
    let Some(scene) = view.mirror.scene() else { return };
    let screen = frame.screen;
    if screen.rows == 0 {
        return;
    }
    let status = i32::from(screen.rows) - 1;
    // What goes under the pane, top to bottom: panel rows, then toasts.
    let room = usize::from(screen.rows / 2);
    let mut lines: Vec<Line> = Vec::new();
    for panel in scene.panels.iter().filter(|panel| !matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TOAST)) {
        for (index, row) in panel.rows.iter().enumerate().take(usize::from(panel.rect.height)) {
            let blank = row.runs.iter().all(|run| run.text.trim().is_empty());
            if !blank && lines.len() < room {
                lines.push(Line::Panel { panel: panel.id, row: index as u16 });
            }
        }
    }
    for id in view.ui.toasts() {
        if lines.len() < room
            && let Some(notification) = scene.notifications.iter().find(|notification| notification.id == id)
        {
            lines.push(Line::Toast { id, text: format!("! {}: {}", clean(&notification.title), clean(&notification.body)) });
        }
    }
    let pane_rows = (status - lines.len() as i32).max(0) as u16;
    let focused = scene.windows.iter().find(|window| scene.focus == Some(window.handle));
    if let Some(window) = focused {
        content(frame, view, colors, window, Rect { left: 0, top: 0, width: screen.cols, height: pane_rows }, true, None);
    }
    for (index, line) in lines.iter().enumerate() {
        let top = i32::from(pane_rows) + index as i32;
        frame.fill(Rect { left: 0, top, width: screen.cols, height: 1 }, &Cell::blank(colors.foreground, colors.background));
        match line {
            Line::Panel { panel, row } => {
                let Some(panel) = scene.panels.iter().find(|candidate| candidate.id == *panel) else { continue };
                draw_row(frame, &panel.rows[usize::from(*row)], colors, &mut Default::default(), 0, top, screen.cols, colors.background);
                frame.hits.push(Rect { left: 0, top, width: screen.cols, height: 1 }, Hit::Panel { panel: panel.id, action: None });
                for target in panel.targets.iter().filter(|target| (target.rect.top..target.rect.top + i32::from(target.rect.height)).contains(&i32::from(*row))) {
                    frame.hits.push(Rect { left: target.rect.left, top, width: target.rect.width, height: 1 }, Hit::Panel { panel: panel.id, action: Some(target.action) });
                }
            }
            Line::Toast { id, text: line } => {
                text(frame, line, 0, top, screen.cols, colors.foreground, colors.background, 0);
                frame.hits.push(Rect { left: 0, top, width: screen.cols, height: 1 }, Hit::Toast { id: *id });
            }
        }
    }
    let (fg, bg) = (colors.background, colors.foreground);
    frame.fill(Rect { left: 0, top: status, width: screen.cols, height: 1 }, &Cell::blank(fg, bg));
    let windows = scene.windows.len();
    let title = focused.map_or("No window", |window| window.title.as_str());
    let right = format!("{windows} window{}  {MENU_HINT} ", if windows == 1 { "" } else { "s" });
    let right_cells = width(&right).min(screen.cols);
    let left_room = screen.cols.saturating_sub(right_cells + 2);
    let left = format!(" {}", fit(title, left_room.saturating_sub(1)));
    text(frame, &left, 0, status, left_room, fg, bg, zydra_proto::attrs::BOLD);
    text(frame, &right, i32::from(screen.cols - right_cells), status, right_cells, fg, bg, 0);
}

enum Line {
    Panel { panel: u32, row: u16 },
    Toast { id: u64, text: String },
}
