// SPDX-License-Identifier: AGPL-3.0-only
//! The local desktop as a window provider (`Capability::WINDOW_PROVIDER`,
//! ZPKM phase 5b mixed panes): the ops that move a provider client from the
//! provider scene it holds to the one now, and the agent's panels (the
//! prompt box, the side chat) as cards of the window they belong to.
//!
//! The server builds the provider scene with its windows in handle order.
//! Handles only grow (overlays' far above windows'), so a window the delta
//! inserts at the end lands where the next snapshot would put it.

use std::collections::BTreeSet;

use zydra_agent_ui::Drawn;
use zydra_proto::provider::{CardCells, ProvidedWindow, ProviderCard, ProviderOp, ProviderSnapshot};
use zydra_proto::scene::{ModelButton, ModelKind, PanelModel, Role};

/// A card's body lines, buttons and text the client's mirror takes
/// (`zydra_proto::mirror`'s model caps).
const MAX_BODY: usize = 64;
const MAX_BUTTONS: usize = 16;
const MAX_TEXT: usize = 4096;

/// The ops that turn `held` into `now`, in an order the client's mirror
/// applies to give `now` (the revision aside).
pub fn delta(held: &ProviderSnapshot, now: &ProviderSnapshot) -> Vec<ProviderOp> {
    let mut ops = Vec::new();
    for window in &held.windows {
        if now.window(window.handle).is_none() {
            ops.push(ProviderOp::RemoveWindow(window.handle));
        }
    }
    for window in &now.windows {
        match held.window(window.handle) {
            None => ops.push(ProviderOp::Window(window.clone())),
            Some(old) if old == window => {}
            Some(old) => window_ops(old, window, &mut ops),
        }
    }
    if held.focus != now.focus {
        ops.push(ProviderOp::Focus(now.focus));
    }
    if held.theme != now.theme {
        ops.push(ProviderOp::Theme(now.theme.clone()));
    }
    if held.pointer != now.pointer {
        ops.push(ProviderOp::Pointer(now.pointer));
    }
    for notification in &held.notifications {
        if !now.notifications.iter().any(|kept| kept.id == notification.id) {
            ops.push(ProviderOp::Dismiss(notification.id));
        }
    }
    for notification in &now.notifications {
        if !held.notifications.contains(notification) {
            ops.push(ProviderOp::Notify(notification.clone()));
        }
    }
    for card in &held.cards {
        if now.card(card.window, card.model.panel).is_none() {
            ops.push(ProviderOp::RemoveCard { window: card.window, panel: card.model.panel });
        }
    }
    for card in &now.cards {
        if held.card(card.window, card.model.panel) != Some(card) {
            ops.push(ProviderOp::Card(card.clone()));
        }
    }
    for image in &now.images {
        if !held.images.contains(image) {
            ops.push(ProviderOp::Image(image.clone()));
        }
    }
    for dock in &held.docks {
        if now.dock(dock.handle).is_none() {
            ops.push(ProviderOp::RemoveDock(dock.handle));
        }
    }
    for dock in &now.docks {
        if held.dock(dock.handle) != Some(dock) {
            ops.push(ProviderOp::Dock(Box::new(dock.clone())));
        }
    }
    // A removed dock's `RemoveDock` took its chat along.
    for chat in &now.chats {
        if held.chat(chat.handle) != Some(chat) {
            ops.push(ProviderOp::Chat(Box::new(chat.clone())));
        }
    }
    ops
}

/// A window that changed: its title, size or flags alone, else the whole.
fn window_ops(old: &ProvidedWindow, new: &ProvidedWindow, ops: &mut Vec<ProviderOp>) {
    let same_rest = ProvidedWindow { title: new.title.clone(), size: new.size, flags: new.flags, ..old.clone() } == *new;
    if !same_rest {
        ops.push(ProviderOp::Window(new.clone()));
        return;
    }
    if old.title != new.title {
        ops.push(ProviderOp::Title { window: new.handle, title: new.title.clone() });
    }
    if old.size != new.size {
        ops.push(ProviderOp::Size { window: new.handle, size: new.size });
    }
    if old.flags != new.flags {
        ops.push(ProviderOp::Flags { window: new.handle, flags: new.flags });
    }
}

/// An agent panel as drawn (the prompt box, the side chat) as a card of
/// `window`: a dialog titled `title` with the panel's lines as its body and
/// its click targets as buttons with the panel's own actions, the label the
/// text the target covers (the newest lines stay when there are too many),
/// and the cells it was drawn with, which a client paints in its place.
pub fn card(drawn: &Drawn, window: Option<u32>, title: &str) -> ProviderCard {
    let lines = drawn.text();
    let mut buttons = Vec::new();
    let mut button_rows = BTreeSet::new();
    for target in &drawn.targets {
        let Some(line) = usize::try_from(target.rect.top).ok().and_then(|row| lines.get(row)) else { continue };
        button_rows.insert(target.rect.top);
        let left = usize::try_from(target.rect.left).unwrap_or(0);
        let label: String = line.chars().skip(left).take(usize::from(target.rect.width)).collect();
        let role = drawn.roles.iter().find(|role| role.action == target.action).map_or(Role::DEFAULT, |role| role.role);
        if buttons.len() < MAX_BUTTONS {
            buttons.push(ModelButton { action: target.action, label: clip(label.trim()), role });
        }
    }
    let body: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(row, _)| !i32::try_from(*row).is_ok_and(|row| button_rows.contains(&row)))
        .map(|(_, line)| line.trim())
        .filter(|line| !line.is_empty())
        .map(clip)
        .collect();
    let body = body[body.len().saturating_sub(MAX_BODY)..].to_vec();
    let surface = super::agent::surface(drawn.clone());
    let cells = CardCells { panel: surface.panel, detail: Some(surface.detail) };
    ProviderCard { window, model: PanelModel { panel: drawn.id, kind: ModelKind::DIALOG, title: clip(title), body, entries: Vec::new(), buttons }, cells: Some(cells) }
}

/// `text` cut to the card's longest text, at a character's edge.
fn clip(text: &str) -> String {
    let mut end = text.len().min(MAX_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use zydra_desktop_paint::cells::{CellRow, CellStyle};
    use zydra_proto::Message;
    use zydra_proto::common::CellPoint;
    use zydra_proto::mirror::Mirror;
    use zydra_proto::provider::{Provider, ProviderDelta, WindowSize, window_flags};
    use zydra_proto::scene::{Content, HitTarget, Image, Notification, PointerShape, TargetRole, Theme};
    use zydra_proto::Rect;

    use super::*;

    fn window(handle: u32, title: &str) -> ProvidedWindow {
        ProvidedWindow {
            handle,
            id: format!("local-{handle}"),
            app: "terminal".into(),
            title: title.into(),
            content: Content::Cells { pane: handle },
            size: WindowSize { cols: 80, rows: 24, width_px: 800, height_px: 480 },
            ..ProvidedWindow::default()
        }
    }

    fn card_of(window: Option<u32>, panel: u32, title: &str) -> ProviderCard {
        ProviderCard { window, model: PanelModel { panel, title: title.into(), ..PanelModel::default() }, cells: None }
    }

    /// Whatever changed between two provider scenes, the delta brings a
    /// client's mirror from the first to the second, the order of the
    /// windows, notifications and cards included.
    #[test]
    fn the_delta_brings_the_mirror_from_the_held_scene_to_the_one_now() {
        let held = ProviderSnapshot {
            revision: 1,
            theme: Theme::default(),
            windows: vec![window(1, "zsh"), window(2, "vim"), window(3, "htop"), window(4, "top")],
            focus: Some(1),
            notifications: vec![Notification { id: 1, title: "one".into(), ..Notification::default() }, Notification { id: 2, title: "two".into(), ..Notification::default() }],
            cards: vec![card_of(Some(1), 21, "Ask about zsh"), card_of(None, 2, "Menu")],
            images: vec![Image { id: 1, width: 1, height: 1, rgba: vec![0; 4] }],
            ..ProviderSnapshot::default()
        };
        let mut now = held.clone();
        now.revision = 2;
        now.windows.remove(1);
        now.windows[0].title = "make".into();
        now.windows[1].size = WindowSize { cols: 40, rows: 12, width_px: 400, height_px: 240 };
        now.windows[1].flags = window_flags::ATTENTION;
        now.windows[2].content = Content::Pixels;
        now.windows[2].app = "browser".into();
        let overlay = ProvidedWindow { handle: 1 << 30, parent: Some(1), at: CellPoint { row: 2, col: 3 }, flags: window_flags::OVERLAY, content: Content::Pixels, ..window(1 << 30, "zsh") };
        now.windows.push(window(5, "new"));
        now.windows.push(overlay);
        now.focus = Some(5);
        now.theme.foreground = [1, 2, 3];
        now.pointer = PointerShape::TEXT;
        now.notifications.remove(0);
        now.notifications.push(Notification { id: 3, title: "three".into(), ..Notification::default() });
        now.cards = vec![card_of(Some(1), 21, "Ask about make"), card_of(Some(5), 22, "Chat")];
        now.images.push(Image { id: 2, width: 1, height: 1, rgba: vec![1; 4] });

        let mut mirror = Mirror::new();
        mirror.apply(&Message::Provider(Provider::Snapshot(held.clone())));
        let ops = delta(&held, &now);
        assert!(ops.contains(&ProviderOp::Title { window: 1, title: "make".into() }), "a title alone goes as Title: {ops:?}");
        assert!(ops.iter().any(|op| matches!(op, ProviderOp::Size { window: 3, .. })), "a size alone goes as Size: {ops:?}");
        let outcome = mirror.apply(&Message::Provider(Provider::Delta(ProviderDelta { revision: 2, ops })));
        assert!(outcome.resync.is_empty());
        assert_eq!(mirror.provider(), Some(&now));
        assert!(delta(&now, &now).is_empty(), "nothing changed, no ops");
    }

    /// A dock's chat model (`CHAT_MODEL`) goes right after its dock, then
    /// alone whenever it changes, and leaves with the dock's removal.
    #[test]
    fn a_docks_chat_model_follows_its_dock_and_leaves_with_it() {
        use zydra_proto::chat::{ChatComposer, ChatModel};
        use zydra_proto::provider::{ProvidedDock, dock_handle, dock_kind};
        let side = dock_handle(dock_kind::SIDE_CHAT);
        let held = ProviderSnapshot { revision: 1, windows: vec![window(1, "zsh")], ..ProviderSnapshot::default() };
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Provider(Provider::Snapshot(held.clone())));
        let mut step = |held: &ProviderSnapshot, now: &ProviderSnapshot| {
            let ops = delta(held, now);
            assert!(mirror.apply(&Message::Provider(Provider::Delta(ProviderDelta { revision: now.revision, ops: ops.clone() }))).resync.is_empty());
            assert_eq!(mirror.provider(), Some(now));
            ops
        };

        let mut opened = held.clone();
        opened.revision = 2;
        opened.docks.push(ProvidedDock { handle: side, kind: dock_kind::SIDE_CHAT, title: "Chat".into(), ..ProvidedDock::default() });
        opened.chats.push(ChatModel { handle: side, panel: 22, ..ChatModel::default() });
        let ops = step(&held, &opened);
        assert!(matches!(ops.as_slice(), [ProviderOp::Dock(_), ProviderOp::Chat(_)]), "{ops:?}");

        let mut typed = opened.clone();
        typed.revision = 3;
        typed.chats[0].composer = ChatComposer { text: "hi".into(), caret: 2, ..ChatComposer::default() };
        assert_eq!(step(&opened, &typed), [ProviderOp::Chat(Box::new(typed.chats[0].clone()))], "the dock unchanged: its chat alone");

        let mut closed = typed.clone();
        closed.revision = 4;
        closed.docks.clear();
        closed.chats.clear();
        assert_eq!(step(&typed, &closed), [ProviderOp::RemoveDock(side)]);
    }

    /// The prompt box as drawn becomes a card of its window: its lines the
    /// body, its option pills the buttons with the box's own actions and
    /// roles.
    #[test]
    fn a_drawn_panel_becomes_a_card_with_its_lines_and_its_targets_as_buttons() {
        let style = CellStyle::plain([255, 255, 255], [0, 0, 0]);
        let row = |text: &str| {
            let mut row = CellRow::default();
            row.text(text, style, 40);
            row
        };
        let drawn = Drawn {
            id: 21,
            rect: Rect { left: 0, top: 0, width: 40, height: 4 },
            rows: vec![row(" Claude wants to run"), row("   "), row("  Allow   Deny  "), row(" Ask about zsh")],
            targets: vec![HitTarget { rect: Rect { left: 1, top: 2, width: 7, height: 1 }, action: 100 }, HitTarget { rect: Rect { left: 9, top: 2, width: 6, height: 1 }, action: 101 }],
            roles: vec![TargetRole { action: 100, role: Role::DEFAULT }, TargetRole { action: 101, role: Role::DANGER }],
            ..Drawn::default()
        };
        let card = card(&drawn, Some(7), "Ask about zsh");
        assert_eq!(card.window, Some(7));
        assert_eq!((card.model.panel, card.model.kind, card.model.title.as_str()), (21, ModelKind::DIALOG, "Ask about zsh"));
        assert_eq!(card.model.body, ["Claude wants to run", "Ask about zsh"]);
        let buttons: Vec<(u32, &str, Role)> = card.model.buttons.iter().map(|button| (button.action, button.label.as_str(), button.role)).collect();
        assert_eq!(buttons, [(100, "Allow", Role::DEFAULT), (101, "Deny", Role::DANGER)]);
    }
}
