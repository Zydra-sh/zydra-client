// SPDX-License-Identifier: AGPL-3.0-only
//! The prompt box: Alt+Shift+A (or the bar's Ask item) turns the status
//! bar into the ask line for a window: what you type, the window and the
//! harness it goes to, its keys ([`PromptBox::ask_line`]; the desktops
//! draw it with `zydra_desktop_paint::status::ask_bar`). Enter sends your
//! message with the window as its context. The turn then grows up from the
//! bar as a sheet, the way the timeline's does: your message, the agent's
//! answer, its tool calls and a permission request, newest at the bottom,
//! at most 40% of the screen, scrolled with PageUp and PageDown. Where
//! there is no bar under it (Cosmoja), the sheet's last row is the ask
//! line itself.
//!
//! Keys: Esc folds it all back into the bar; the strip's keys never reach
//! the window's program.

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;
use zydra_proto::input::{Key, KeyAction};
use zydra_desktop_paint::status::ASK_MARK;
use zydra_proto::scene::Decoration;
use zydra_proto::Rect;

use super::chat::{Chat, Entry};
use super::composer::{Composer, Edit};
use crate::gate::Gate;
use crate::request::{self, Did};
use crate::transcript::{self, Act};
use crate::{Colors, Drawn};

/// The prompt box's panel id.
pub const PROMPT_PANEL: u32 = 21;
/// The sheet's height, at most, in percent of the screen's.
const SHEET_SHARE: u16 = 40;
/// The sheet's width, at most: as wide as the timeline's sheet, centred.
const SHEET_COLUMNS: u16 = 100;

/// What a key or click in the box asks the desktop to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Redraw,
    /// Send this message on the box's window.
    Send(String),
    /// Answer a permission request with this option.
    Answer(crate::gate::Answer),
    /// The strip closed.
    Closed,
    /// Save offered file `id` on this computer.
    Download(u64),
    /// Fetch remote picture `src` of `session`: its Load was clicked.
    LoadMedia { session: String, src: String },
}

/// The ask line as the bar shows it: the text in view, the caret's column
/// in it, and whether it is the placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskLine {
    pub text: String,
    pub cursor: u16,
    pub placeholder: bool,
}

/// The open prompt box of window `handle`: the desktop's own window key
/// (the local desktop's `u32` handle, the guest's `Uuid`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptBox<W> {
    pub handle: W,
    /// The window's title, for the empty ask line.
    pub title: String,
    pub composer: Composer,
    /// The ask line is open and takes the keys.
    pub strip: bool,
    /// The option Enter answers, and what was shown of the open request.
    picked: request::Picked,
    gate: Gate,
    ui: zydra_ui::UiState,
}

fn answered(did: Option<Did>) -> Outcome {
    match did {
        Some(Did::Answer(answer)) => Outcome::Answer(answer),
        Some(Did::Changed) => Outcome::Redraw,
        None => Outcome::Ignored,
    }
}

fn sheet_key() -> u64 {
    zydra_ui::key(&["prompt", "sheet"])
}

impl<W> PromptBox<W> {
    pub fn open(handle: W, title: &str, draft: Composer) -> Self {
        Self { handle, title: title.to_owned(), composer: draft, strip: true, picked: request::Picked::default(), gate: Gate::default(), ui: zydra_ui::UiState::default() }
    }

    /// A key while the strip is open.
    pub fn key(&mut self, key: &Key, chat: Option<&Chat>) -> Outcome {
        if key.action == KeyAction::Release {
            return Outcome::Ignored;
        }
        if self.composer.is_empty()
            && let Some(did) = request::key(&self.gate, &mut self.ui, &mut self.picked, chat, key)
        {
            return answered(Some(did));
        }
        match key.key.as_str() {
            "Escape" if key.mods == 0 => {
                self.strip = false;
                return Outcome::Closed;
            }
            "PageUp" | "PageDown" if key.mods == 0 => {
                request::scroll(&mut self.ui, sheet_key(), if key.key == "PageUp" { 10 } else { -10 });
                return Outcome::Redraw;
            }
            _ => {}
        }
        match self.composer.key(key) {
            Edit::Changed => Outcome::Redraw,
            Edit::Send(text) => {
                self.ui.reset_scroll(sheet_key());
                Outcome::Send(text)
            }
            Edit::Unchanged => Outcome::Ignored,
        }
    }

    /// The wheel over the sheet: up is positive.
    pub fn wheel(&mut self, lines: i32) -> Outcome {
        request::scroll(&mut self.ui, sheet_key(), lines);
        Outcome::Redraw
    }

    /// Screen `viewer` is in place: drawings and presses are its from here on.
    /// See [`Gate::screen`].
    pub fn screen(&self, viewer: u32, watches: bool, waited: bool) {
        self.gate.screen(viewer, watches, waited);
    }

    /// When the sheet next looks different by itself: the open request can
    /// be allowed.
    pub fn next_change(&self) -> Option<std::time::Instant> {
        self.gate.next_change()
    }

    pub fn text(&mut self, text: &str) -> Outcome {
        match self.composer.insert(text) {
            Edit::Unchanged => Outcome::Ignored,
            _ => Outcome::Redraw,
        }
    }

    /// A click on a target of the sheet.
    pub fn action(&mut self, action: u32, chat: Option<&Chat>) -> Outcome {
        match transcript::clicked(action) {
            Some(Act::Toggle(entry)) => match chat.and_then(|chat| chat.entries.get(entry)) {
                Some(Entry::Tool { tool }) => {
                    self.ui.toggle(transcript::tool_key(&tool.id));
                    Outcome::Redraw
                }
                _ => Outcome::Ignored,
            },
            Some(Act::Option { tag, option }) => answered(request::click(&self.gate, &mut self.ui, &mut self.picked, chat, tag, option)),
            Some(Act::Download(id)) => Outcome::Download(id),
            Some(Act::Media(entry, n)) => match chat.and_then(|chat| crate::rich_view::clicked(chat, entry, n)) {
                Some(crate::rich_view::Clicked::Load { session, src }) => Outcome::LoadMedia { session, src },
                Some(crate::rich_view::Clicked::Toggle { src }) => {
                    self.ui.toggle(crate::rich_view::paused_key(&src));
                    Outcome::Redraw
                }
                // The side chat opens a picture full size; the sheet is short.
                Some(crate::rich_view::Clicked::Open { .. }) | None => Outcome::Ignored,
            },
            None => Outcome::Ignored,
        }
    }

    /// The ask line in `room` columns: the line the caret is on, moved
    /// left as far as it takes to keep the caret in view; else what to ask.
    pub fn ask_line(&self, room: u16, harness: &str) -> AskLine {
        if self.composer.text().is_empty() {
            return AskLine { text: format!("Ask {harness} about {}", self.title), cursor: 0, placeholder: true };
        }
        let (lines, (col, line)) = self.composer.layout(u16::MAX / 2);
        let text = lines.get(line).cloned().unwrap_or_default();
        let room = room.max(2);
        // Graphemes dropped from the left until the caret fits.
        let mut skip = 0u16;
        let mut shown = text.as_str();
        while col.saturating_sub(skip) >= room {
            let Some(first) = shown.graphemes(true).next() else { break };
            skip += first.width() as u16;
            shown = &shown[first.len()..];
        }
        AskLine { text: shown.to_owned(), cursor: col - skip, placeholder: false }
    }

    /// The sheet over `area`, the screen above the bar (or above the dock),
    /// its bottom on the area's: the turn since your last message, and
    /// with `input` the ask line as its last row. `None` with nothing to
    /// show or once Esc folded it.
    pub fn draw(&self, colors: &Colors, area: Rect, chat: Option<&Chat>, harness: &str, input: bool) -> Option<Drawn> {
        use zydra_ui::layout::*;
        use zydra_ui::parts;
        if !self.strip || area.width < 8 || area.height < 3 {
            return None;
        }
        let t = &colors.ui;
        let cx = parts::Cx { t, ui: &self.ui };
        let width = area.width.min(SHEET_COLUMNS);
        let inner = width.saturating_sub(4);
        // The whole turn: your last message and all after it.
        let from = chat.and_then(|chat| chat.entries.iter().rposition(|entry| matches!(entry, Entry::User { .. })));
        let mut items: Vec<(Sz, zydra_ui::El<'_>)> = Vec::new();
        if let (Some(chat), Some(from)) = (chat, from) {
            items.push(auto(transcript::list(cx, chat, from)));
        }
        let turn = !items.is_empty() || chat.is_some_and(|chat| !chat.asked.is_empty());
        let running = chat.filter(|chat| chat.running());
        if !turn && !input {
            return None;
        }
        // The turn scrolls from its end; an open request stays under it, its
        // question and the start of what it asks in sight.
        let body = transcript::turn(cx, col(items), sheet_key(), chat, &self.gate, &self.picked);
        let natural = if turn { u16::try_from(body.height(inner)).unwrap_or(u16::MAX) } else { 0 };
        let chrome = u16::from(turn) * 2 + u16::from(running.is_some()) + u16::from(input);
        // A request that needs more than the sheet's share gets it.
        let least = u16::try_from(body.least(inner)).unwrap_or(u16::MAX).saturating_add(chrome).min(area.height);
        let most = (area.height * SHEET_SHARE / 100).max(3).max(least);
        let height = natural.saturating_add(chrome).min(most).max(1);
        let mut rows: Vec<(Sz, zydra_ui::El<'_>)> = Vec::new();
        if turn {
            rows.push(px(1, gap(1)));
            rows.push(fill(Box::new(body)));
            rows.push(px(1, gap(1)));
        }
        if let Some(chat) = running {
            rows.push(px(1, transcript::working(cx, chat, "Esc")));
        }
        if input {
            rows.push(px(1, self.ask_row(t, harness, inner)));
        }
        let tree = frame(col(rows)).pad(0, 2, 0, 2).el();
        let surface = paint(tree.as_ref(), &[], width, height, t.text, t.base);
        self.ui.painted(&surface);
        let rect = Rect { left: area.left + i32::from(area.width.saturating_sub(width) / 2), top: area.top + i32::from(area.height) - i32::from(height), width, height };
        // A hairline along the top edge, as the timeline's sheet has.
        let edge = Decoration::Edge { row: 0, left: 0, right: width, color: colors.hairline };
        let painted = surface.lower();
        let pictures = crate::rich_view::pictures(&painted.pictures, chat, &self.ui);
        let mut drawn = Drawn::painted(PROMPT_PANEL, rect, painted, vec![edge], colors);
        drawn.pictures = pictures;
        self.gate.drew(&drawn.seen);
        drawn.gate = self.gate.clone();
        Some(drawn)
    }

    /// The ask line as the sheet's last row, where no bar shows it: the
    /// segment and chevron, the text with its caret, the harness.
    fn ask_row(&self, t: &zydra_ui::Theme, harness: &str, inner: u16) -> zydra_ui::El<'static> {
        use zydra_ui::layout::*;
        use zydra_ui::{St, parts};
        let seg = St { bold: true, ..St::on(t.segment_text, t.segment) };
        let mark = line(vec![sp(format!(" {ASK_MARK} Ask "), seg), sp(parts::ARROW, St::on(t.segment, t.base)), sp(" ", St::default())]);
        let who = line(vec![sp(format!("  {harness}"), St::fg(t.muted))]);
        let room = inner.saturating_sub(tw(harness) + 12);
        let ask = self.ask_line(room, harness);
        let text = if ask.placeholder { St::fg(t.muted).italic() } else { St::fg(t.text) };
        let caret = Caret { text: ask.text, st: text, cursor: (!ask.placeholder || self.composer.text().is_empty()).then_some(ask.cursor), t: *t };
        row(vec![auto(mark), fill(Box::new(caret)), auto(who)])
    }
}

/// One line of typed text with the caret drawn on it.
struct Caret {
    text: String,
    st: zydra_ui::St,
    cursor: Option<u16>,
    t: zydra_ui::Theme,
}

impl zydra_ui::W for Caret {
    fn width(&self) -> u16 {
        self.text.width() as u16 + 1
    }

    fn height(&self, _: u16) -> u32 {
        1
    }

    fn paint(&self, s: &mut zydra_ui::Surface, r: zydra_ui::Rect) {
        s.put(r.x, r.y, &self.text, self.st, r.w);
        if let Some(cursor) = self.cursor {
            let x = r.x + i32::from(cursor);
            let mut col = 0u16;
            let under = self.text.graphemes(true).find(|g| {
                let at = col;
                col += g.width() as u16;
                at >= cursor
            });
            s.put(x, r.y, under.unwrap_or(" "), zydra_ui::St::on(self.t.base, self.t.text), 2);
            if s.clip().contains(x, r.y) {
                s.caret = Some((x, r.y));
            }
        }
    }
}

#[cfg(test)]
mod tests;
