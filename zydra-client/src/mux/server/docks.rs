// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja v2's docks on a provider connection granted `PROVIDER_DOCKS`
//! (`zydra_proto::provider`, "Docks"): the side chat and the Feed go to
//! the client as drawn panels it places in its own docks, each under its
//! dock handle. The client names a dock as it names a window: `Provide` is
//! the size the panel is drawn at, `Input` its keys, text and wheel,
//! `Focus` gives it the keys, `Hide` closes it, and `CardAction` with the
//! dock's handle is a click on one of its targets. `CardAction` with
//! `DOCK_TOGGLE` opens or closes a dock by kind (the menu bar's Dock menu,
//! Alt+Shift+F).
//!
//! The Feed is a second `SideChat` opened on its Feed tab. The side chat's
//! handlers (`side_outcome`, `panel_action`) work on `agent.side`, so the
//! Feed's chat takes that place while one of them runs for it
//! ([`Server::as_feed`]).
//!
//! With `CHAT_MODEL` granted too, the side chat's dock comes as data as
//! well (`ProviderOp::Chat`, [`Server::provider_chats`]): the client draws
//! it with widgets of its own, and its clicks come back as the dock's
//! `CardAction` with the same action ids.

use std::time::Duration;

use zydra_agent_ui::rich_view;
use zydra_agent_ui::side::{SideChat, Tab};
use zydra_agent_ui::wire::Media;
use zydra_desktop_paint::brand;
use zydra_proto::input::Key;
use zydra_proto::chat::{ChatEntry, ChatModel, ToolBody};
use zydra_proto::scene::Image;
use zydra_proto::provider::{DOCK_TOGGLE, WINDOW_CLOSE, ProvidedDock, Provider, WindowEvent, WindowSize, dock_handle, dock_kind};
use zydra_proto::Rect;
use zydra_term_input::keymap::Command;

use super::Server;
use crate::mux::keymap::Dispatch;

/// A dock's width before the client gives it a size: the side chat's is
/// the owner's 52 columns (2026-12-21), the Feed's 40.
const SIDE_COLS: u16 = 52;
const FEED_COLS: u16 = 40;

const SIDE: u32 = dock_handle(dock_kind::SIDE_CHAT);
const FEED: u32 = dock_handle(dock_kind::FEED);

/// The side chat model's pictures: how many get pixels, their image ids
/// in the provider scene (past the icons'), and their longest side.
const CHAT_PICTURES: u32 = 8;
const CHAT_PICTURE_FIRST: u32 = 6000;
const CHAT_PICTURE_SIDE: u32 = 768;

impl Server {
    /// The attached client places the side chat and the Feed as docks.
    pub(super) fn has_docks(&self) -> bool {
        self.client.as_ref().is_some_and(|client| client.provider && client.docks)
    }

    /// A provider message for a dock, handled here; false for every other
    /// message. A focus on a window takes the keys from the docks and goes
    /// on to the window.
    pub(super) fn dock_message(&mut self, message: &Provider) -> bool {
        if !self.has_docks() {
            return false;
        }
        match message {
            Provider::Provide(provide) if is_dock(provide.window) => {
                if self.dock_sizes.insert(provide.window, provide.size) != Some(provide.size) {
                    self.scene_dirty = true;
                }
            }
            Provider::Hide { window } if is_dock(*window) => self.close_dock(*window),
            Provider::Focus { window: Some(window) } if is_dock(*window) => self.focus_dock(Some(*window)),
            Provider::Focus { .. } => {
                self.focus_dock(None);
                return false;
            }
            Provider::Input(input) if is_dock(input.window) => match &input.event {
                WindowEvent::Key(key) => self.dock_key(input.window, key),
                WindowEvent::Text { text, .. } => {
                    self.on_dock(input.window, |server| {
                        if let Some(outcome) = server.agent.side.as_mut().map(|side| side.text(text)) {
                            server.side_outcome(outcome);
                        }
                    });
                }
                WindowEvent::Scroll(scroll) => {
                    self.on_dock(input.window, |server| {
                        if let Some(outcome) = server.agent.side.as_mut().map(|side| side.wheel(-i32::from(scroll.dy) * 3)) {
                            server.side_outcome(outcome);
                        }
                    });
                }
                // A click goes as the target's `CardAction`; a press
                // anywhere in the dock as its `Focus`.
                WindowEvent::Pointer(_) => {}
            },
            Provider::CardAction { window: Some(window), panel, action } if is_dock(*window) => {
                let (panel, action) = (*panel, *action);
                self.on_dock(*window, |server| server.panel_action(panel, action));
            }
            Provider::CardAction { window: None, panel: DOCK_TOGGLE, action } => self.toggle_dock(*action),
            // A tab's ×: the window closes as Alt+W closes it.
            Provider::CardAction { window: Some(window), panel: WINDOW_CLOSE, .. } => {
                if self.windows.contains_key(window) || self.captures.contains_key(window) {
                    self.provided_command(*window, Command::CloseWindow);
                }
            }
            _ => return false,
        }
        true
    }

    /// The side chat as data, under its dock's handle, for a client
    /// granted `CHAT_MODEL`; none for the Feed (a drawn page). With
    /// `PICTURES` granted too, its ready pictures come as images of the
    /// provider scene (the first [`CHAT_PICTURES`] of them, each at most
    /// [`CHAT_PICTURE_SIDE`] px a side), and the shortest frame gap of a
    /// playing video says when to send the next frame.
    pub(super) fn provider_chats(&self) -> (Vec<ChatModel>, Vec<Image>, Option<Duration>) {
        let client = self.client.as_ref();
        let granted = self.has_docks() && client.is_some_and(|client| client.chat_model);
        let Some(side) = self.agent.side.as_ref().filter(|_| granted) else { return (Vec::new(), Vec::new(), None) };
        let with_pictures = client.is_some_and(|client| client.pictures);
        let titles = self.window_titles();
        let title = |id: &str| titles.get(id).cloned();
        let chat = side.chat(&self.agent.chats);
        let harness = chat.map_or(self.agent.harness.as_str(), |chat| chat.harness.as_str());
        let mut images = Vec::new();
        let mut video: Option<Duration> = None;
        let mut frames = self.chat_frames.borrow_mut();
        // Pictures past the cache's size are old frames of a video, or of
        // answers scrolled away: read again when they come back.
        if frames.len() > 4 * CHAT_PICTURES as usize {
            frames.clear();
        }
        let mut picture = |media: &Media, playing: bool| {
            if !with_pictures || images.len() >= CHAT_PICTURES as usize {
                return 0;
            }
            let frame = rich_view::frame_now(media, playing);
            let key = (media.file.clone(), frame);
            if !frames.contains_key(&key) {
                let longest = media.width.max(media.height).max(1);
                let fit = |value: u32| if longest > CHAT_PICTURE_SIDE { ((u64::from(value) * u64::from(CHAT_PICTURE_SIDE) / u64::from(longest)) as u32).max(1) } else { value.max(1) };
                let (width, height) = (fit(media.width), fit(media.height));
                let Some(pixels) = rich_view::pixels(media, frame, (0, 0, media.width, media.height), width, height, brand::DARK.dock) else { return 0 };
                frames.insert(key.clone(), (width as u16, height as u16, pixels.rgba().to_vec()));
            }
            let (width, height, rgba) = &frames[&key];
            let id = CHAT_PICTURE_FIRST + images.len() as u32;
            images.push(Image { id, width: *width, height: *height, rgba: rgba.clone() });
            if playing && media.frames > 1 {
                let gap = Duration::from_millis(u64::from(media.gap_ms.max(40)));
                video = Some(video.map_or(gap, |shortest| shortest.min(gap)));
            }
            id
        };
        let model = side.model(&self.agent.chats, &title, &self.agent.harness_label(chat), self.agent.auth.get(harness), &mut picture);
        self.chat_sheets.borrow_mut().push(side.handed_over(&self.agent.chats));
        (vec![transmissible(ChatModel { handle: SIDE, ..model })], images, video)
    }

    /// The docks as drawn at the sizes the client gave them.
    pub(super) fn provider_docks(&self) -> Vec<ProvidedDock> {
        if !self.has_docks() {
            return Vec::new();
        }
        let colors = zydra_agent_ui::Colors::new(&self.theme());
        let titles = self.window_titles();
        let title = |id: &str| titles.get(id).cloned();
        let rows = self.desktop.screen().rows.saturating_sub(2).max(1);
        let mut docks = Vec::new();
        for (kind, chat, name, cols) in [(dock_kind::SIDE_CHAT, self.agent.side.as_ref(), "Chat", SIDE_COLS), (dock_kind::FEED, self.agent.feed.as_ref(), "Feed", FEED_COLS)] {
            let Some(side) = chat else { continue };
            let handle = dock_handle(kind);
            let size = self.dock_sizes.get(&handle).copied().unwrap_or(WindowSize { cols, rows, width_px: 0, height_px: 0 });
            let chat = side.chat(&self.agent.chats);
            let harness = chat.map_or(self.agent.harness.as_str(), |chat| chat.harness.as_str());
            // The Feed dock shows its Feed only: drawn a row taller, its
            // chat's own tab row (General, Feed) goes.
            let feed = kind == dock_kind::FEED;
            let rect = Rect { left: 0, top: 0, width: size.cols, height: size.rows + u16::from(feed) };
            let drawn = side.draw(&colors, rect, &self.agent.chats, &title, &self.agent.harness_label(chat), self.agent.auth.get(harness));
            // The window draws the chat from its model instead.
            if !(self.client.as_ref().is_some_and(|client| client.chat_model) && kind == dock_kind::SIDE_CHAT && side.shows_chat()) {
                self.presented(&drawn, None);
            }
            let mut surface = crate::mux::agent::surface(drawn);
            if feed {
                without_first_row(&mut surface.panel, &mut surface.detail);
            }
            let detail = Some(surface.detail);
            docks.push(ProvidedDock { handle, kind, title: name.into(), panel: surface.panel, detail, focused: side.focused });
        }
        docks
    }

    /// Opens the dock of `kind`, or closes it when open.
    fn toggle_dock(&mut self, kind: u32) {
        let Some(handle) = u16::try_from(kind).ok().filter(|kind| [dock_kind::SIDE_CHAT, dock_kind::FEED].contains(kind)).map(dock_handle) else { return };
        if self.dock_chat(handle).is_some() {
            self.close_dock(handle);
            return;
        }
        if handle == SIDE {
            self.command(Command::SideChat);
            return;
        }
        if let Some(prompt) = self.agent.prompt.as_mut() {
            prompt.strip = false;
        }
        if let Some(side) = self.agent.side.as_mut() {
            side.focused = false;
        }
        let mut feed = SideChat::open(Tab::Feed);
        feed.focused = true;
        self.agent.feed = Some(feed);
        if let Err(why) = self.agent.warm(&self.events) {
            self.notify(None, "Agent", &why);
        }
        self.scene_dirty = true;
    }

    fn close_dock(&mut self, handle: u32) {
        match handle {
            SIDE if self.agent.side.is_some() => {
                self.agent.side = None;
                self.side_window = None;
                self.desktop.set_dock(0);
                self.after_layout();
            }
            FEED => self.agent.feed = None,
            _ => return,
        }
        self.dock_sizes.remove(&handle);
        self.scene_dirty = true;
    }

    /// Gives dock `handle` the keys, or none of them the keys.
    fn focus_dock(&mut self, handle: Option<u32>) {
        let mut changed = false;
        for (dock, chat) in [(SIDE, self.agent.side.as_mut()), (FEED, self.agent.feed.as_mut())] {
            if let Some(chat) = chat {
                let focused = handle == Some(dock);
                changed |= chat.focused != focused;
                chat.focused = focused;
            }
        }
        if handle.is_some()
            && let Some(prompt) = self.agent.prompt.as_mut()
        {
            prompt.strip = false;
        }
        self.scene_dirty |= changed;
    }

    /// A key in dock `handle`: its chat's, else the desktop's command for
    /// it (Alt+Shift+S, Alt+P), run as for a window.
    fn dock_key(&mut self, handle: u32, key: &Key) {
        let unread = self.on_dock(handle, |server| {
            let titles = server.window_titles();
            let title = |id: &str| titles.get(id).cloned();
            let side = server.agent.side.as_mut()?;
            let outcome = side.key(key, &server.agent.chats, &title);
            if outcome == zydra_agent_ui::side::Outcome::Ignored {
                return Some(());
            }
            server.side_outcome(outcome);
            None
        });
        if unread.flatten().is_some()
            && let Dispatch::Run(command) = self.keys.dispatch_provided(key)
        {
            self.command(command);
        }
    }

    fn dock_chat(&self, handle: u32) -> Option<&SideChat> {
        match handle {
            SIDE => self.agent.side.as_ref(),
            FEED => self.agent.feed.as_ref(),
            _ => None,
        }
    }

    /// `act` on the chat of dock `handle` as the side chat; None when that
    /// dock is closed.
    fn on_dock<R>(&mut self, handle: u32, act: impl FnOnce(&mut Self) -> R) -> Option<R> {
        self.dock_chat(handle)?;
        Some(if handle == FEED { self.as_feed(act) } else { act(self) })
    }

    /// `act` with the Feed's chat in the side chat's place, and back.
    fn as_feed<R>(&mut self, act: impl FnOnce(&mut Self) -> R) -> R {
        std::mem::swap(&mut self.agent.side, &mut self.agent.feed);
        let side_window = self.side_window.take();
        let out = act(self);
        std::mem::swap(&mut self.agent.side, &mut self.agent.feed);
        self.side_window = side_window;
        self.scene_dirty = true;
        out
    }
}

/// A tool row's line in the transcript at most, in bytes; the client cuts
/// it at the dock's edge anyway.
const TOOL_LINE: usize = 4096;

/// `model` with the tool rows' lines short enough that the whole goes in
/// one frame. What is asked goes whole.
pub(super) fn transmissible(mut model: ChatModel) -> ChatModel {
    for entry in &mut model.entries {
        let ChatEntry::Tool(tool) = entry else { continue };
        for part in &mut tool.body {
            match part {
                ToolBody::Output { lines, .. } => {
                    for line in lines.iter_mut().filter(|line| line.len() > TOOL_LINE) {
                        *line = zydra_agent_ui::text::cut(line, TOOL_LINE);
                    }
                }
                ToolBody::Diff(diff) => {
                    for line in diff.hunks.iter_mut().flatten().filter(|line| line.text.len() > TOOL_LINE) {
                        line.text = zydra_agent_ui::text::cut(&line.text, TOOL_LINE);
                        line.lit.retain(|(_, to)| *to as usize <= TOOL_LINE);
                    }
                }
                ToolBody::Note(_) => {}
            }
        }
    }
    model
}

fn is_dock(handle: u32) -> bool {
    handle == SIDE || handle == FEED
}

/// `panel` and its painted `detail` without the first row: everything
/// below moves up one, and what lay only on that row goes.
fn without_first_row(panel: &mut zydra_proto::scene::Panel, detail: &mut zydra_proto::scene::PanelDetail) {
    use zydra_proto::scene::Decoration;
    let rect = |rect: &mut Rect| {
        if rect.top >= 1 {
            rect.top -= 1;
            true
        } else {
            rect.height = rect.height.saturating_sub(1);
            rect.height > 0
        }
    };
    let row = |row: &mut u16| {
        let kept = *row >= 1;
        *row = row.saturating_sub(1);
        kept
    };
    detail.decorations.retain_mut(|decoration| match decoration {
        Decoration::Fill { rect: area, .. } | Decoration::Outline { rect: area, .. } | Decoration::Qr { rect: area, .. } | Decoration::Selection { rect: area, .. } => rect(area),
        Decoration::Edge { row: at, .. } | Decoration::Rule { row: at, .. } | Decoration::Caret { row: at, .. } | Decoration::Dots { row: at, .. } => row(at),
        Decoration::Divider { top, bottom, .. } | Decoration::Seam { top, bottom, .. } => {
            *top = top.saturating_sub(1);
            row(bottom)
        }
    });
    detail.graphics.retain_mut(|graphic| row(&mut graphic.row));
    if panel.rows.is_empty() {
        return;
    }
    panel.rows.remove(0);
    panel.rect.height = panel.rect.height.saturating_sub(1);
    panel.targets.retain(|target| target.rect.top >= 1);
    for target in &mut panel.targets {
        target.rect.top -= 1;
    }
    panel.caret = panel.caret.filter(|caret| caret.row >= 1).map(|caret| zydra_proto::CellPoint { row: caret.row - 1, ..caret });
}
