// SPDX-License-Identifier: AGPL-3.0-only
//! Notification toasts (`frontend/src/app/render/notifications.ts`): a
//! card at the bottom left for each notification that arrived while this
//! client runs (those in its first snapshot are history), for a while or
//! until the scene drops it; a click focuses its window. [`super::Ui`]
//! keeps which ones show; this draws them, newest at the bottom.

use zydra_proto::Rect;
use zydra_proto::cosmoja::{LayoutMode, metrics};
use zydra_proto::scene::Notification;

use super::{Colors, View, fit, outline, text, width};
use crate::frame::{Cell, Frame, Hit};

/// The widest a toast gets.
const TOAST_COLS: u16 = 48;
/// Body lines a toast shows at most.
const BODY_LINES: usize = 2;
/// Server text is cut to this many characters before it is drawn.
pub const MAX_TEXT: usize = 512;

pub fn draw(frame: &mut Frame, view: &View, colors: &Colors) {
    let Some(scene) = view.mirror.scene() else { return };
    let screen = frame.screen;
    let cosmoja = view.mirror.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA);
    let mut bottom = i32::from(screen.rows) - if cosmoja { i32::from(metrics::DOCK_ROWS) } else { 1 };
    let cols = TOAST_COLS.min(screen.cols.saturating_sub(2));
    if cols < 8 {
        return;
    }
    for id in view.ui.toasts().rev() {
        let Some(notification) = scene.notifications.iter().find(|notification| notification.id == id) else { continue };
        let body = lines(notification, cols - 4);
        let height = (body.len() + 3) as u16;
        let top = bottom - i32::from(height);
        if top < 1 {
            break;
        }
        let rect = Rect { left: 1, top, width: cols, height };
        let bg = colors.surface();
        frame.fill(rect, &Cell::blank(colors.foreground, bg));
        if !view.painted {
            outline(frame, rect, colors.accent(0), [true; 4]);
        }
        let title = fit(&clean(&notification.title), cols - 4);
        text(frame, &title, rect.left + 2, top + 1, width(&title), colors.foreground, bg, zydra_proto::attrs::BOLD);
        for (index, line) in body.iter().enumerate() {
            text(frame, line, rect.left + 2, top + 2 + index as i32, cols - 4, colors.muted(), bg, 0);
        }
        frame.hits.push(rect, Hit::Toast { id });
        bottom = top;
    }
}

/// Server text cut to [`MAX_TEXT`] characters, its line breaks spaces.
pub fn clean(text: &str) -> String {
    text.chars().take(MAX_TEXT).map(|char| if char.is_control() { ' ' } else { char }).collect()
}

/// A notification's body as at most [`BODY_LINES`] lines of `cols` cells.
fn lines(notification: &Notification, cols: u16) -> Vec<String> {
    let body = clean(&notification.body);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in body.split(' ').filter(|word| !word.is_empty()) {
        let next = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if width(&next) <= cols {
            line = next;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        line = word.to_owned();
        if lines.len() == BODY_LINES {
            break;
        }
    }
    if !line.is_empty() && lines.len() < BODY_LINES {
        lines.push(line);
    }
    lines.truncate(BODY_LINES);
    if let Some(last) = lines.last_mut() {
        *last = fit(last, cols);
    }
    lines
}
