// SPDX-License-Identifier: AGPL-3.0-only
//! The side chat as GUI widgets, from the desktop's [`ChatModel`]
//! (`Capability::CHAT_MODEL`): the session tabs in the dock's strip row,
//! the transcript (your messages raised with the purple bar, the agent's
//! Markdown in proportional type with code in JetBrains Mono, tool rows that
//! fold behind a disclosure triangle, diff cards with line numbers and
//! word tints, the permission card with its buttons and keycaps), the
//! working line, and the composer: a text field with caret, selection and
//! placeholder over the key hints and the readout. The transcript scrolls
//! here, by pixels; everything else stays put. Square and flush: the dock
//! fills its box edge to edge, one hairline to the panes.

use zydra_agent_ui::gate::{By, Gate, Seen, Ticket, Verdict};
use zydra_proto::chat::{Change, ChatAsk, ChatBar, ChatBlock, ChatEntry, ChatModel, ChatOption, ChatSpan, ChatTool, DiffLine, OptionKind, PlanState, ToolBody, ToolState, span};
use zydra_proto::input::KeyAction;

use super::super::fb::{Fb, PxRect, mix};
use super::text::{Request, Shaped, Style, Text};
use super::{Action, Cx, Item, List, Op};

/// The dock as built for one model, size and pointer state.
#[derive(Default)]
pub struct Built {
    /// The tabs, the working line, the composer and the hints.
    pub fixed: List,
    /// The transcript, laid out from the viewport's top as if not scrolled.
    pub body: List,
    pub viewport: PxRect,
    /// The transcript's height.
    pub total: i32,
    /// The request: its ticket at the gate, and from where to where of the
    /// transcript (as `body`) its words go.
    pub asked: Option<(Ticket, i32, i32)>,
    /// How many of its lines are still under the viewport.
    #[cfg(test)]
    pub below: usize,
}

#[derive(Default)]
pub struct ChatView {
    /// Decides whether an answer may allow the request.
    pub gate: Gate,
    /// Pixels scrolled up from the transcript's end (0: pinned to it).
    pub from_bottom: i32,
    pub hover: Option<Action>,
    pub pressed: Option<Action>,
    key: Option<(ChatModel, PxRect, u32, u32, Option<Action>, Option<Action>, i32, u64, bool)>,
    pub built: Built,
    /// Text marked in the transcript.
    pub marked: Option<Marked>,
    /// The pointer is marking it: its button is down.
    pub marking: bool,
}

/// A place in the transcript: which of its marked-up texts, and the byte.
type Spot = (usize, usize);

/// Marked text: from where the press was to where the pointer went, and
/// what it says (what a copy takes, whatever comes after).
#[derive(Clone, Debug, PartialEq)]
pub struct Marked {
    from: Spot,
    to: Spot,
    pub text: String,
}

impl ChatView {
    /// How far the transcript is scrolled from its top.
    pub fn scroll_top(&self) -> i32 {
        let room = (self.built.total - self.built.viewport.h as i32).max(0);
        (room - self.from_bottom).clamp(0, room)
    }

    /// Lays the dock out in `area` (the strip row included, `header` px
    /// tall), unless nothing it shows changed.
    pub fn build(&mut self, cx: &mut Cx, area: PxRect, header: u32, model: &ChatModel) {
        let ticket = model.asked.as_ref().map(|asked| ticket(&self.gate, asked));
        let open = ticket.is_some_and(|ticket| self.gate.open(ticket));
        let key = (model.clone(), area, header, cx.z.s.to_bits(), self.hover, self.pressed, self.from_bottom, pictures_signature(model, cx.images), open);
        if self.key.as_ref() == Some(&key) {
            return;
        }
        cx.hover = self.hover;
        cx.pressed = self.pressed;
        let before = self.built.asked.map(|(ticket, ..)| ticket);
        self.built = build(cx, area, header, model, self.from_bottom, ticket.map(|ticket| (ticket, open)));
        // A new request too tall for the room opens at its start.
        if let Some((ticket, from, to)) = self.built.asked
            && before != Some(ticket)
            && to - from > self.built.viewport.h as i32
        {
            self.show(from);
            self.built = build(cx, area, header, model, self.from_bottom, Some((ticket, open)));
        }
        let room = (self.built.total - self.built.viewport.h as i32).max(0);
        self.from_bottom = self.from_bottom.clamp(0, room);
        // The transcript changed under the marked text: nothing is marked.
        if !self.marking
            && let Some(marked) = &self.marked
            && self.text_between(marked.from, marked.to) != marked.text
        {
            self.marked = None;
        }
        self.key = Some((key.0, key.1, key.2, key.3, key.4, key.5, self.from_bottom, key.7, key.8));
    }

    /// Scrolls so that `y` of the transcript is at the viewport's top.
    fn show(&mut self, y: i32) {
        let room = (self.built.total - self.built.viewport.h as i32).max(0);
        self.from_bottom = (room - (y - self.built.viewport.y)).clamp(0, room);
    }

    /// The part of the request in the viewport, in pixels of its height.
    fn seen(&self, area: PxRect) -> Option<Seen> {
        let (ticket, start, end) = self.built.asked?;
        let clip = self.built.viewport.intersect(area);
        let (top, rows) = (self.scroll_top(), end - start);
        // Two pixels of a line's leading may be cut.
        let (from, to) = ((clip.y + top - start).max(0), (clip.bottom() + top + 2 - start).min(rows));
        (from < to).then(|| Seen { key: ticket.key(), width: area.w.min(0xFFFF) as u16, rows: rows as u32, from: from as u32, to: to as u32, ..Seen::default() })
    }

    pub fn paint(&self, fb: &mut Fb, text: &mut Text, area: PxRect) {
        self.gate.frame(0, 0, &Vec::from_iter(self.seen(area)));
        self.built.fixed.paint(fb, text, 0, area);
        let (top, clip) = (self.scroll_top(), self.built.viewport.intersect(area));
        self.built.body.paint(fb, text, -top, clip);
        let Some(marked) = &self.marked else { return };
        self.between(marked.from, marked.to, |x, y, bounds, shaped, from, to| {
            let clip = clip.intersect(PxRect { y: bounds.y - top, ..bounds });
            for (x0, y0, x1, y1) in shaped.boxes(from, to) {
                let rect = PxRect::from_edges(x + x0.floor() as i32, y - top + y0.floor() as i32, x + x1.ceil() as i32, y - top + y1.ceil() as i32);
                fb.blend_fill(rect, super::SELECTION, 110, clip);
            }
        });
    }

    /// Each marked-up text from `from` to `to` (either way round) with its
    /// place in the unscrolled transcript and its bytes between them.
    fn between(&self, from: Spot, to: Spot, mut each: impl FnMut(i32, i32, PxRect, &Shaped, usize, usize)) {
        let (from, to) = (from.min(to), from.max(to));
        let body = &self.built.body;
        for (index, item) in body.words.iter().enumerate().skip(from.0).take(to.0 + 1 - from.0) {
            let Item { op: Op::Text { x, y, shaped }, bounds } = &body.items[*item] else { continue };
            let end = if index == to.0 { to.1 } else { shaped.text.len() };
            each(*x, *y, *bounds, shaped, if index == from.0 { from.1 } else { 0 }, end);
        }
    }

    /// The text from `from` to `to`: texts under one another on lines of
    /// their own, those beside one another (a table's cells) with a tab.
    fn text_between(&self, from: Spot, to: Spot) -> String {
        let mut out = String::new();
        let mut row = None;
        self.between(from, to, |_, y, _, shaped, from, to| {
            if let Some(row) = row {
                out.push(if row == y { '\t' } else { '\n' });
            }
            row = Some(y);
            out.push_str(shaped.text.get(from..to).unwrap_or_default());
        });
        out
    }

    /// The spot nearest to window pixel `x`, `y`.
    fn spot(&self, x: i32, y: i32) -> Option<Spot> {
        let y = y.clamp(self.built.viewport.y, self.built.viewport.bottom()) + self.scroll_top();
        let body = &self.built.body;
        let off = |at: i32, from: i32, to: i32| (from - at).max(at - to).max(0);
        body.words
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match &body.items[*item].op {
                Op::Text { x: left, y: top, shaped } => {
                    let away = (off(y, *top, *top + shaped.height as i32), off(x, *left, *left + shaped.width as i32));
                    Some((away, (index, shaped.byte_at((x - left) as f32, (y - top) as f32))))
                }
                _ => None,
            })
            .min_by_key(|(away, _)| *away)
            .map(|(_, spot)| spot)
    }

    /// A press on the transcript at `x`, `y`, off its targets: marking
    /// starts there. False outside the transcript.
    pub fn mark(&mut self, x: i32, y: i32) -> bool {
        let Some(spot) = self.built.viewport.contains(x, y).then(|| self.spot(x, y)).flatten() else { return false };
        self.marked = Some(Marked { from: spot, to: spot, text: String::new() });
        self.marking = true;
        true
    }

    /// The pointer went to `x`, `y` while marking.
    pub fn mark_to(&mut self, x: i32, y: i32) {
        if let Some(spot) = self.spot(x, y)
            && let Some(marked) = &mut self.marked
        {
            marked.to = spot;
        }
    }

    /// The button went up: the text marked, if any.
    pub fn mark_end(&mut self) -> Option<String> {
        self.marking = false;
        let marked = self.marked.take()?;
        let text = self.text_between(marked.from, marked.to);
        if text.is_empty() {
            return None;
        }
        self.marked = Some(Marked { text: text.clone(), ..marked });
        Some(text)
    }

    /// The target at `x`, `y`.
    pub fn hit(&self, x: i32, y: i32) -> Option<Action> {
        if self.built.viewport.contains(x, y)
            && let Some((_, action)) = self.built.body.hit_at(x, y + self.scroll_top())
        {
            return Some(action);
        }
        self.built.fixed.hit_at(x, y).map(|(_, action)| action)
    }

    /// The wheel: `lines` up (positive) or down.
    pub fn wheel(&mut self, lines: i32, line_px: i32) -> bool {
        let room = (self.built.total - self.built.viewport.h as i32).max(0);
        let next = (self.from_bottom + lines * line_px).clamp(0, room);
        let changed = next != self.from_bottom;
        self.from_bottom = next;
        changed
    }

    /// Changes the pointer state; whether the dock looks different.
    pub fn set_hover(&mut self, hover: Option<Action>, pressed: Option<Action>) -> bool {
        let changed = (hover, pressed) != (self.hover, self.pressed);
        self.hover = hover;
        self.pressed = pressed;
        changed
    }

    /// Enter while `asked` waits for an answer: the answer it gives, or
    /// None where the gate lets none out. Of a request not read to its end
    /// it shows the next part.
    pub fn enter(&mut self, asked: &ChatAsk) -> Option<u32> {
        let chosen = asked.options.iter().find(|option| option.chosen)?;
        self.answer(asked, chosen, By::Key(KeyAction::Press))
    }

    /// A click on `action`: None where it answers `asked` and the gate
    /// doesn't let it.
    pub fn click(&mut self, asked: Option<&ChatAsk>, action: u32) -> Option<u32> {
        let Some((asked, option)) = asked.and_then(|asked| Some((asked, asked.options.iter().find(|option| option.action == action)?))) else { return Some(action) };
        let tag = self.built.asked.map_or(0, |(ticket, ..)| ticket.tag());
        self.answer(asked, option, By::Click { tag, mask: u32::MAX })
    }

    fn answer(&mut self, asked: &ChatAsk, option: &ChatOption, by: By) -> Option<u32> {
        let ticket = ticket(&self.gate, asked);
        match self.gate.verdict(by, ticket, option.kind != OptionKind::Reject) {
            Verdict::Go => {
                self.gate.acted();
                Some(option.action)
            }
            Verdict::Unread => {
                let (built, start, _) = self.built.asked.filter(|(built, ..)| *built == ticket)?;
                let read = self.gate.read(built);
                // A little of the part before stays in sight.
                self.show(start + read as i32 - self.built.viewport.h as i32 / 8);
                self.gate.acted();
                None
            }
            Verdict::Early | Verdict::No => None,
        }
    }

    /// Lays the dock out anew at the next build: the text's faces changed.
    pub fn refresh(&mut self) {
        self.key = None;
    }

    /// What the dock shows now, as a number for the painter.
    pub fn signature(&self) -> (i32, Option<Action>, Option<Action>, Option<(Spot, Spot)>, bool) {
        let open = self.built.asked.is_some_and(|(ticket, ..)| self.gate.open(ticket));
        (self.from_bottom, self.hover, self.pressed, self.marked.as_ref().map(|marked| (marked.from, marked.to)), open)
    }
}

/// `asked` at the gate: all it says, but not which answer Enter gives.
fn ticket(gate: &Gate, asked: &ChatAsk) -> Ticket {
    let ChatAsk { question, risk, body, options } = asked;
    let options: Vec<_> = options.iter().map(|option| (&option.label, option.kind != OptionKind::Reject, option.action)).collect();
    gate.ticket((question, risk, format!("{body:?}"), options))
}

/// What the model's pictures show, as a number: their images' ids and
/// sizes and a sample of their bytes, so a video's next frame (the same
/// image id) is drawn again.
pub fn pictures_signature(model: &ChatModel, images: &[zydra_proto::scene::Image]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for entry in &model.entries {
        let ChatEntry::Media { image: id, .. } = entry else { continue };
        if let Some(image) = images.iter().find(|image| image.id == *id) {
            (image.id, image.width, image.height).hash(&mut hash);
            image.rgba.iter().step_by(997).for_each(|byte| byte.hash(&mut hash));
        }
    }
    hash.finish()
}

/// The dock's layout: everything in device px.
pub fn build(cx: &mut Cx, area: PxRect, header: u32, model: &ChatModel, from_bottom: i32, ticket: Option<(Ticket, bool)>) -> Built {
    let open = ticket.is_some_and(|(_, open)| open);
    let p = *cx.p;
    let z = cx.z;
    let mut fixed = List::default();
    fixed.fill(area, p.dock);
    // The strip row: the session tabs, Stop, the settings, the dock's ×.
    let head = PxRect::new(area.x, area.y, area.w, header.min(area.h));
    tabs(cx, &mut fixed, head, model);
    let pad = z.px(14.0);
    let inner = PxRect::from_edges(area.x + pad, head.bottom(), area.right() - pad, area.bottom());
    // From the bottom: the hints and readout, the composer, the working line.
    let foot_h = z.px(30.0);
    let foot = PxRect::from_edges(inner.x, inner.bottom() - foot_h, inner.right(), inner.bottom());
    footer(cx, &mut fixed, foot, model);
    let field = composer(cx, &mut fixed, inner, foot.y, model);
    let mut bottom = field.y - z.px(8.0);
    if let Some((words, keys)) = &model.working {
        let row = PxRect::from_edges(inner.x, bottom - z.px(26.0), inner.right(), bottom);
        working(cx, &mut fixed, row, words, keys);
        bottom = row.y - z.px(2.0);
    }
    let bar_w = z.px(6.0);
    let text_right = area.right() - pad.max(bar_w + z.px(6.0));
    let column = PxRect::from_edges(area.x + pad, head.bottom(), text_right, bottom);
    // A permission card that is not all in view, too tall for the
    // transcript's room or scrolled away, has its answers in place under
    // the transcript, with the lines still to come counted by them.
    let inset = z.px(12.0);
    let more_h = z.px(22.0);
    let pinned = model.asked.as_ref().filter(|asked| from_bottom > 0 || permission(cx, &mut List::default(), column, 0, asked, true, open) > column.h as i32).map(|asked| {
        let height = answers(cx, &mut List::default(), column.x + inset, 0, column.w as i32 - 2 * inset, asked, open) + more_h + 2 * inset;
        let card = PxRect::new(column.x, bottom - z.px(6.0) - height, column.w, height as u32);
        bottom = card.y - z.px(6.0);
        (asked, card)
    });
    fixed.fill(PxRect::new(area.x, bottom, area.w, z.hair()), p.hair);
    // The transcript between the strip and the fixed rows, a scrollbar on
    // its right.
    let viewport = PxRect::from_edges(area.x, head.bottom(), area.right(), bottom);
    let mut body = List::default();
    // As long as it needs: only the viewport cuts it.
    let column = PxRect { h: u32::MAX / 4, ..column };
    let mut end = transcript(cx, &mut body, column, model);
    let (first, start) = (body.words.len(), end);
    if let Some(asked) = &model.asked {
        end = permission(cx, &mut body, column, end, asked, pinned.is_none(), open) + z.px(16.0);
    }
    let total = end - viewport.y;
    let shown = viewport.h as i32;
    let room = (total - shown).max(0);
    let top = (room - from_bottom).clamp(0, room);
    // Its lines past the viewport's end.
    let edge = viewport.bottom() + top;
    let below: usize = body.words[first..]
        .iter()
        .filter_map(|item| match &body.items[*item].op {
            Op::Text { y, shaped, .. } => Some(shaped.lines.iter().filter(|(line, height, _)| *y as f32 + line + height > edge as f32 + 2.0).count()),
            _ => None,
        })
        .sum();
    if let Some((asked, card)) = pinned {
        let mut inside = List::default();
        let (x, w) = (column.x + inset, column.w as i32 - 2 * inset);
        if below > 0 {
            let row = PxRect::new(x, card.y + inset - z.px(4.0), w.max(1) as u32, more_h as u32);
            let words = format!("\u{2193} {below} more {} below", if below == 1 { "line" } else { "lines" });
            cx.label(&mut inside, row, x, &words, Style::sans(z.label, p.orange).bold());
        }
        answers(cx, &mut inside, x, card.y + inset + more_h, w, asked, open);
        raise(cx, &mut fixed, card, inside);
    }
    let words = body.words[first..].iter().filter_map(|item| match &body.items[*item].op {
        Op::Text { y, shaped, .. } => Some(y + shaped.height.ceil() as i32),
        _ => None,
    });
    let asked = ticket.and_then(|(ticket, _)| Some((ticket, start, words.max()?)));
    let mut built = Built { fixed, body, viewport, total, asked, #[cfg(test)] below };
    let track = PxRect::new(area.right() - bar_w - z.px(2.0), viewport.y + z.px(2.0), bar_w as u32, viewport.h.saturating_sub(2 * z.px(2.0) as u32));
    cx.scrollbar(&mut built.fixed, track, shown, total, top);
    built
}

fn tabs(cx: &mut Cx, list: &mut List, head: PxRect, model: &ChatModel) {
    let p = *cx.p;
    let z = cx.z;
    list.fill(head, p.dock);
    list.fill(PxRect::new(head.x, head.bottom() - z.hair() as i32, head.w, z.hair()), p.hair);
    // Right to left: the dock's ×, the settings, Stop.
    let side = head.h as i32;
    let close = PxRect::new(head.right() - side, head.y, side as u32, head.h - z.hair());
    cx.close(list, close, Action::CloseDock);
    let gear = PxRect::new(close.x - side, head.y, side as u32, head.h - z.hair());
    sliders(cx, list, gear, Action::Card(model.gear));
    let mut right = gear.x;
    if let Some(stop) = model.stop {
        let style = cx.sans(z.label, p.danger).bold();
        let width = cx.text.width("Stop", style).ceil() as i32 + z.px(26.0);
        let rect = PxRect::new(right - width, head.y, width as u32, head.h - z.hair());
        if let Some(fill) = cx.state_fill(Action::Card(stop), None) {
            list.fill(rect, fill);
        }
        let box_side = z.px(8.0);
        list.fill(PxRect::new(rect.x + z.px(8.0), rect.y + (rect.h as i32 - box_side) / 2, box_side as u32, box_side as u32), p.danger);
        cx.label(list, rect, rect.x + z.px(20.0), "Stop", style);
        list.hit(rect, Action::Card(stop));
        right = rect.x;
    }
    let strip = PxRect::from_edges(head.x, head.y, right, head.bottom() - z.hair() as i32);
    let mut x = strip.x;
    for tab in &model.tabs {
        let style = if tab.shown { cx.sans(z.label, p.ink).bold() } else { cx.sans(z.label, p.muted) };
        let close_w = if tab.close.is_some() { z.px(20.0) } else { 0 };
        let words = cx.fit(&tab.label, style, (z.px(180.0) - z.px(24.0) - close_w) as f32);
        let label = cx.line(&words, style);
        let width = (label.width.ceil() as i32 + z.px(24.0) + close_w).min(z.px(180.0));
        if x + width > strip.right() {
            break;
        }
        let rect = PxRect::new(x, strip.y, width as u32, strip.h + z.hair());
        let action = Action::Card(tab.action);
        let ground = if tab.shown { Some(mix(p.dock, p.ink, 14)) } else { None };
        if let Some(fill) = cx.state_fill(action, ground) {
            list.fill(rect, fill);
        }
        if tab.shown && model.focused {
            list.fill(PxRect::new(rect.x, rect.y, rect.w, z.px(2.0) as u32), p.purple);
        }
        list.fill(PxRect::new(rect.right() - z.hair() as i32, rect.y + z.px(5.0), z.hair(), rect.h.saturating_sub(2 * z.px(5.0) as u32)), p.hair);
        let text_box = PxRect::from_edges(rect.x, rect.y, rect.right() - close_w - z.px(4.0), rect.bottom());
        let ty = rect.y + ((rect.h as f32 - label.height) / 2.0).round() as i32;
        list.text(rect.x + z.px(12.0), ty, label, text_box);
        list.hit(rect, action);
        if let Some(close) = tab.close {
            let side = z.px(16.0);
            let at = PxRect::new(rect.right() - close_w - z.px(2.0), rect.y + (rect.h as i32 - side) / 2, side as u32, side as u32);
            cx.close(list, at, Action::Card(close));
        }
        x = rect.right();
    }
}

/// The settings' icon: two slider tracks with their knobs.
fn sliders(cx: &mut Cx, list: &mut List, rect: PxRect, action: Action) {
    if let Some(fill) = cx.state_fill(action, None) {
        list.fill(rect, fill);
    }
    let color = if cx.hover == Some(action) { cx.p.ink } else { cx.p.muted };
    let s = cx.z.s;
    let (cx0, cy0) = (rect.x as f32 + rect.w as f32 / 2.0, rect.y as f32 + rect.h as f32 / 2.0);
    for (dy, knob) in [(-3.5, -2.5), (3.5, 2.5)] {
        let y = cy0 + dy * s;
        list.push(Op::Line { from: (cx0 - 6.0 * s, y), to: (cx0 + 6.0 * s, y), width: 1.2 * s, color }, rect);
        list.push(Op::Disc { cx: cx0 + knob * s, cy: y, r: 2.4 * s, ring: 0.0, color }, rect);
    }
    list.hit(rect, action);
}

/// The working line: a ring with its lit dot, the words, the stop keys.
fn working(cx: &mut Cx, list: &mut List, row: PxRect, words: &str, keys: &str) {
    let p = *cx.p;
    let z = cx.z;
    let (ccx, ccy) = (row.x as f32 + 6.0 * z.s, row.y as f32 + row.h as f32 / 2.0);
    list.push(Op::Disc { cx: ccx, cy: ccy, r: 5.0 * z.s, ring: 1.5 * z.s, color: mix(p.dock, p.purple, 110) }, row);
    list.push(Op::Disc { cx: ccx, cy: ccy - 5.0 * z.s, r: 2.0 * z.s, ring: 0.0, color: p.purple }, row);
    let style = cx.sans(z.label, p.ink).italic();
    cx.label(list, row, row.x + z.px(20.0), words, style);
    let hint = [(keys.to_owned(), "stop".to_owned())];
    let words_w = cx.text.width("stop", Style::sans(z.caption, p.muted)).ceil() as i32;
    let cap_w = keys.split('+').map(|cap| cx.text.width(cap, Style::sans(z.caption * 0.92, p.ink).bold()).ceil() as i32 + z.px(13.0)).sum::<i32>();
    let at = PxRect::from_edges(row.right() - words_w - cap_w - z.px(8.0), row.y, row.right(), row.bottom());
    cx.hints(list, at, &hint);
}

/// The composer: a square text field over the footer, as tall as its
/// lines (up to six); returns its rect.
fn composer(cx: &mut Cx, list: &mut List, inner: PxRect, above: i32, model: &ChatModel) -> PxRect {
    let p = *cx.p;
    let z = cx.z;
    let pad_x = z.px(10.0);
    let pad_y = z.px(8.0);
    let width = inner.w as i32 - 2 * pad_x;
    let composer = &model.composer;
    let empty = composer.text.is_empty();
    let style = if empty { Style::sans(z.body, p.muted).italic() } else { Style::sans(z.body, p.ink) };
    let words = if empty { composer.placeholder.as_str() } else { composer.text.as_str() };
    let runs = [(words, style)];
    let request = Request { runs: &runs, wrap: Some(width as f32), line_height: 1.4, caret: model.focused.then_some(if empty { 0 } else { composer.caret as usize }), selection: composer.selection.map(|(a, b)| (a as usize, b as usize)) };
    let shaped = cx.text.shape(&request);
    let line_h = (z.body * 1.4).round() as i32;
    let lines = shaped.lines.len().clamp(1, 6) as i32;
    let h = lines * line_h + 2 * pad_y;
    let field = PxRect::new(inner.x, above - z.px(2.0) - h, inner.w, h as u32);
    list.fill(field, mix(p.dock, p.ground, 150));
    list.outline(field, z.hair(), if model.focused { p.purple } else { mix(p.lift, p.ink, 30) });
    let text_box = PxRect::from_edges(field.x + pad_x, field.y + pad_y, field.right() - pad_x, field.bottom() - pad_y);
    // Past six lines, the caret's line stays in view.
    let caret_y = shaped.caret.map_or(0.0, |(_, top, height)| top + height);
    let lift = (caret_y.ceil() as i32 - text_box.h as i32).max(0);
    list.text(text_box.x, text_box.y - lift, shaped, text_box);
    list.hit(field, Action::Composer);
    field
}

/// The keys under the chat, and the readout on the right.
fn footer(cx: &mut Cx, list: &mut List, row: PxRect, model: &ChatModel) {
    let p = *cx.p;
    let z = cx.z;
    let mut readout = model.harness.clone();
    if let Some(more) = &model.readout {
        readout = format!("{readout} \u{00B7} {more}");
    }
    let style = Style::sans(z.caption, p.muted);
    let shaped = cx.line(&readout, style);
    let width = shaped.width.ceil() as i32;
    let readout_box = PxRect::from_edges((row.right() - width).max(row.x), row.y, row.right(), row.bottom());
    let y = row.y + ((row.h as f32 - shaped.height) / 2.0).round() as i32;
    list.text(readout_box.x, y, shaped, readout_box);
    let hints_box = PxRect::from_edges(row.x, row.y, readout_box.x - z.px(12.0), row.bottom());
    cx.hints(list, hints_box, &model.hints);
}

/// The transcript in `column` from its top, an open request left out;
/// returns where it ends.
fn transcript(cx: &mut Cx, list: &mut List, column: PxRect, model: &ChatModel) -> i32 {
    let z = cx.z;
    let mut y = column.y + z.px(14.0);
    let gap = z.px(16.0);
    if let Some((label, action)) = &model.chip {
        let words = Style::sans(z.label, cx.p.muted);
        let row = PxRect::new(column.x, y, column.w, z.px(28.0) as u32);
        let x = cx.label(list, row, column.x, "Runs on", words);
        let rect = cx.button(list, x + z.px(8.0), y, None, &format!("{label} \u{25BE}"), cx.p.ink, false, Action::Card(*action), column);
        y = rect.bottom() + gap;
    }
    for entry in &model.entries {
        y = self::entry(cx, list, column, y, entry) + gap;
    }
    y
}

/// Spans as text runs in `base`: bold, italic, code in JetBrains Mono and
/// the lit purple, links underlined.
fn runs(spans: &[ChatSpan], base: Style, code: f32, lit: u32) -> Vec<(&str, Style)> {
    spans
        .iter()
        .map(|piece| {
            let mut style = base;
            if piece.style & span::BOLD != 0 {
                style = style.bold();
            }
            if piece.style & span::ITALIC != 0 {
                style = style.italic();
            }
            if piece.style & span::CODE != 0 {
                style = Style { color: lit, ..Style::mono(code, lit) };
            }
            if piece.style & span::LINK != 0 {
                style = Style { underline: true, color: lit, ..style };
            }
            (piece.text.as_str(), style)
        })
        .collect()
}

/// Wrapped prose at `x`, `y`, `width` wide; returns its bottom.
fn prose(cx: &mut Cx, list: &mut List, x: i32, y: i32, width: i32, runs: &[(&str, Style)]) -> i32 {
    if runs.iter().all(|(text, _)| text.is_empty()) {
        return y;
    }
    let shaped = cx.shape(runs, Some(width.max(1) as f32), 1.45);
    let bottom = y + shaped.height.ceil() as i32;
    list.words(x, y, shaped, PxRect::from_edges(x, y, x + width, bottom));
    bottom
}

fn entry(cx: &mut Cx, list: &mut List, column: PxRect, y: i32, entry: &ChatEntry) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let (x, w) = (column.x, column.w as i32);
    match entry {
        ChatEntry::User { text, attached } => {
            let pad = z.px(10.0);
            let bar = z.px(2.0);
            let runs = [(text.as_str(), Style::sans(z.body, p.ink))];
            let shaped = cx.shape(&runs, Some((w - 2 * pad - bar) as f32), 1.45);
            let mut h = shaped.height.ceil() as i32 + 2 * pad;
            let chips_y = y + h - pad + z.px(6.0);
            if !attached.is_empty() {
                h += z.px(26.0);
            }
            let block = PxRect::new(x, y, w as u32, h as u32);
            list.fill(block, mix(p.dock, p.ink, 16));
            list.fill(PxRect::new(x, y, bar as u32, h as u32), p.purple);
            let text_box = PxRect::from_edges(x + bar + pad, y + pad, block.right() - pad, y + pad + shaped.height.ceil() as i32);
            list.words(text_box.x, text_box.y, shaped, text_box);
            let mut cx_ = x + bar + pad;
            for label in attached {
                let style = Style::sans(z.caption, p.muted);
                let words = cx.line(label, style);
                let chip = PxRect::new(cx_, chips_y, (words.width.ceil() as i32 + z.px(12.0)) as u32, z.px(20.0) as u32).intersect(PxRect::from_edges(x, y, block.right() - pad, block.bottom()));
                list.fill(chip, p.lift);
                let ty = chip.y + ((chip.h as f32 - words.height) / 2.0).round() as i32;
                list.text(chip.x + z.px(6.0), ty, words, chip);
                cx_ = chip.right() + z.px(6.0);
            }
            block.bottom()
        }
        ChatEntry::Agent(blocks) => {
            let mut y = y;
            for (index, each) in blocks.iter().enumerate() {
                if index > 0 {
                    y += z.px(8.0);
                }
                y = block(cx, list, x, y, w, each);
            }
            y
        }
        ChatEntry::Thought => {
            let style = Style::sans(z.label, p.muted).italic();
            let row = PxRect::new(x, y, w as u32, z.px(20.0) as u32);
            cx.label(list, row, x, "\u{2026} thought", style);
            row.bottom()
        }
        ChatEntry::Tool(tool) => self::tool(cx, list, x, y, w, tool),
        ChatEntry::Plan(items) => {
            let mut y = y;
            for (text, state) in items {
                let line_h = (z.body * 1.45).round() as i32;
                let (icx, icy) = (x as f32 + 6.0 * z.s, y as f32 + line_h as f32 / 2.0);
                let bounds = PxRect::new(x, y, z.px(14.0) as u32, line_h as u32);
                status_icon(list, icx, icy, z.s, match state {
                    PlanState::Done => ToolState::Done,
                    PlanState::Running => ToolState::Running,
                    PlanState::Pending => ToolState::Waiting,
                }, &p, bounds);
                let color = if *state == PlanState::Done { p.muted } else { p.ink };
                y = prose(cx, list, x + z.px(20.0), y, w - z.px(20.0), &[(text.as_str(), Style::sans(z.body, color))]) + z.px(2.0);
            }
            y
        }
        ChatEntry::Note(text) | ChatEntry::Hint(text) => prose(cx, list, x, y, w, &[(text.as_str(), Style::sans(z.body, p.muted).italic())]),
        ChatEntry::Stopped(why) => prose(cx, list, x, y, w, &[(&format!("Stopped ({why})"), Style::sans(z.label, p.muted).italic())]),
        ChatEntry::Error(text) => {
            let bar = z.px(2.0);
            let bottom = prose(cx, list, x + bar + z.px(10.0), y + z.px(4.0), w - bar - z.px(10.0), &[(text.as_str(), Style::sans(z.body, p.danger))]) + z.px(4.0);
            list.fill(PxRect::new(x, y, bar as u32, (bottom - y) as u32), p.danger);
            bottom
        }
        ChatEntry::Download { label, action } | ChatEntry::Button { label, action } => cx.button(list, x, y, None, label, p.ink, false, Action::Card(*action), column).bottom(),
        ChatEntry::Media { image, width, height, alt, hint, action } => {
            // At its own size, narrower to fit the column, at most 360 px
            // tall; its caption and what a click does under it.
            let (width, height) = ((*width).max(1) as f32, (*height).max(1) as f32);
            let mut shown_w = (w as f32).min(width * z.s);
            let mut shown_h = height * shown_w / width;
            if shown_h > z.px(360.0) as f32 {
                shown_h = z.px(360.0) as f32;
                shown_w = width * shown_h / height;
            }
            let rect = PxRect::new(x, y, shown_w.round().max(1.0) as u32, shown_h.round().max(1.0) as u32);
            match cx.images.iter().find(|held| held.id == *image).filter(|_| *image != 0).and_then(|held| picture(held, rect.w, rect.h)) {
                Some(rgba) => list.push(Op::Image { rect, rgba }, rect),
                None => list.fill(rect, mix(p.dock, p.ground, 150)),
            }
            list.outline(rect, z.hair(), p.hair);
            if *action != 0 {
                list.hit(rect, Action::Card(*action));
            }
            let mut runs = vec![(alt.as_str(), Style::sans(z.caption, p.muted).italic())];
            if !hint.is_empty() {
                runs.push(("   ", Style::sans(z.caption, p.muted)));
                runs.push((hint.as_str(), Style::sans(z.caption, p.muted)));
            }
            prose(cx, list, x, rect.bottom() + z.px(6.0), w, &runs)
        }
    }
}

/// One Markdown block at `x`, `y`, `w` wide; returns its bottom.
fn block(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, each: &ChatBlock) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let body = Style::sans(z.body, p.ink);
    match each {
        ChatBlock::Heading(level, spans) => {
            let size = match level {
                1 => z.body * 1.3,
                2 => z.body * 1.15,
                _ => z.body * 1.05,
            };
            let runs = runs(spans, Style::sans(size, p.ink).bold(), z.code, p.purple_lit);
            prose(cx, list, x, y + z.px(4.0), w, &runs)
        }
        ChatBlock::Para(spans) => {
            let runs = runs(spans, body, z.code, p.purple_lit);
            prose(cx, list, x, y, w, &runs)
        }
        ChatBlock::Item { depth, mark, spans } => {
            let indent = z.px(16.0) * i32::from(*depth);
            let mark_w = z.px(if mark.chars().count() > 1 { 22.0 } else { 14.0 });
            let mark_box = PxRect::new(x + indent, y, mark_w as u32, (z.body * 1.45).round() as u32);
            let shaped = cx.line(mark, Style::sans(z.body, p.muted));
            list.text(mark_box.x, y + ((mark_box.h as f32 - shaped.height) / 2.0).round() as i32, shaped, mark_box);
            let runs = runs(spans, body, z.code, p.purple_lit);
            prose(cx, list, x + indent + mark_w, y, w - indent - mark_w, &runs)
        }
        ChatBlock::Quote(spans) => {
            let runs = runs(spans, Style::sans(z.body, p.muted).italic(), z.code, p.purple_lit);
            let bottom = prose(cx, list, x + z.px(12.0), y, w - z.px(12.0), &runs);
            list.fill(PxRect::new(x, y, z.px(2.0) as u32, (bottom - y).max(0) as u32), p.lift);
            bottom
        }
        ChatBlock::Rule => {
            list.fill(PxRect::new(x, y + z.px(6.0), w as u32, z.hair()), p.hair);
            y + z.px(12.0)
        }
        ChatBlock::Code { lang, lines } => code_card(cx, list, x, y, w, lang, lines),
        ChatBlock::Table { head, rows } => table(cx, list, x, y, w, head, rows),
        ChatBlock::Chart(bars) => chart(cx, list, x, y, w, bars),
        ChatBlock::Diff(diff) => diff_view(cx, list, x, y, w, &diff.path, &diff.hunks, false),
    }
}

/// Fenced code: a sunk card, its language top right, lines in JetBrains
/// Mono, cut at the card's edge (never wrapped).
fn code_card(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, lang: &str, lines: &[String]) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let pad = z.px(10.0);
    let line_h = (z.code * 1.45).round() as i32;
    let h = lines.len().max(1) as i32 * line_h + 2 * pad;
    let card = PxRect::new(x, y, w.max(1) as u32, h as u32);
    list.fill(card, mix(p.dock, p.ground, 170));
    list.outline(card, z.hair(), p.hair);
    let inner = PxRect::from_edges(card.x + pad, card.y + pad, card.right() - pad, card.bottom() - pad);
    if !lang.is_empty() {
        let style = Style::sans(z.caption, p.muted);
        let shaped = cx.line(lang, style);
        let lx = (card.right() - pad - shaped.width.ceil() as i32).max(inner.x);
        list.text(lx, card.y + z.px(4.0), shaped, card);
    }
    for (index, text) in lines.iter().enumerate() {
        let shaped = cx.line(text, Style::mono(z.code, p.ink));
        let ty = inner.y + index as i32 * line_h + ((line_h as f32 - shaped.height) / 2.0).round() as i32;
        list.words(inner.x, ty, shaped, inner);
    }
    card.bottom()
}

/// A chart: one row a bar, the label on the left, the bar scaled to the
/// largest value in its own brand shade, the value as written on the right
/// in mono.
fn chart(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, bars: &[ChatBar]) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let shades = [p.purple, p.crema, p.orange, p.purple_lit, p.tip];
    let row_h = z.px(24.0);
    let label_style = Style::sans(z.label, p.ink);
    let value_style = Style::mono(z.code, p.muted);
    let labels: Vec<_> = bars.iter().map(|bar| cx.line(&bar.label, label_style)).collect();
    let values: Vec<_> = bars.iter().map(|bar| cx.line(&bar.shown, value_style)).collect();
    let label_w = (labels.iter().map(|shaped| shaped.width.ceil() as i32).max().unwrap_or(0) + z.px(12.0)).min(w * 2 / 5);
    let value_w = values.iter().map(|shaped| shaped.width.ceil() as i32).max().unwrap_or(0) + z.px(12.0);
    let track = (w - label_w - value_w).max(z.px(24.0));
    let mut y = y;
    for (index, ((bar, label), value)) in bars.iter().zip(labels).zip(values).enumerate() {
        let row = PxRect::new(x, y, w.max(1) as u32, row_h as u32);
        let label_box = PxRect::new(x, y, (label_w - z.px(12.0)).max(1) as u32, row_h as u32);
        list.text(x, y + ((row_h as f32 - label.height) / 2.0).round() as i32, label, label_box);
        let length = (i64::from(track) * i64::from(bar.permille.min(1000)) / 1000) as i32;
        let thick = z.px(10.0);
        list.fill(PxRect::new(x + label_w, y + (row_h - thick) / 2, length.max(z.hair() as i32) as u32, thick as u32), shades[index % shades.len()]);
        let vx = row.right() - value.width.ceil() as i32;
        list.text(vx, y + ((row_h as f32 - value.height) / 2.0).round() as i32, value, row);
        y += row_h;
    }
    y
}

/// A picture's pixels at `width` x `height`, from the scene's image.
fn picture(image: &zydra_proto::scene::Image, width: u32, height: u32) -> Option<std::sync::Arc<[u8]>> {
    use zydra_desktop_paint::frame::{PixelFrame, resample};
    let frame = PixelFrame::new(u32::from(image.width), u32::from(image.height), image.rgba.as_slice().into()).ok()?;
    if (frame.width(), frame.height()) == (width, height) {
        return Some(image.rgba.as_slice().into());
    }
    Some(resample(&frame, width, height).rgba().into())
}

fn table(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, head: &[String], rows: &[Vec<String>]) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let cols = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0)).max(1);
    let col_w = w / cols as i32;
    let row_h = z.px(24.0);
    let mut y = y;
    for (index, row) in std::iter::once(head.to_vec()).chain(rows.iter().cloned()).enumerate() {
        let style = if index == 0 { Style::sans(z.label, p.ink).bold() } else { Style::sans(z.label, p.ink) };
        for (col, cell) in row.iter().enumerate().take(cols) {
            let rect = PxRect::new(x + col as i32 * col_w, y, (col_w - z.px(8.0)).max(1) as u32, row_h as u32);
            let shaped = cx.line(cell, style);
            list.words(rect.x, rect.y + ((rect.h as f32 - shaped.height) / 2.0).round() as i32, shaped, rect);
        }
        y += row_h;
        list.fill(PxRect::new(x, y - z.hair() as i32, w as u32, z.hair()), p.hair);
    }
    y
}

/// A tool's state as a small icon centred at `cx`, `cy`.
fn status_icon(list: &mut List, cx: f32, cy: f32, s: f32, state: ToolState, p: &super::super::paint::Palette, bounds: PxRect) {
    match state {
        ToolState::Waiting => list.push(Op::Disc { cx, cy, r: 4.0 * s, ring: 1.2 * s, color: p.muted }, bounds),
        ToolState::Running => {
            list.push(Op::Disc { cx, cy, r: 4.5 * s, ring: 1.4 * s, color: mix(p.dock, p.purple, 120) }, bounds);
            list.push(Op::Disc { cx, cy, r: 2.0 * s, ring: 0.0, color: p.purple }, bounds);
        }
        ToolState::Done => {
            let width = 1.5 * s;
            list.push(Op::Line { from: (cx - 3.5 * s, cy + 0.2 * s), to: (cx - 1.0 * s, cy + 2.8 * s), width, color: p.crema }, bounds);
            list.push(Op::Line { from: (cx - 1.0 * s, cy + 2.8 * s), to: (cx + 4.0 * s, cy - 3.0 * s), width, color: p.crema }, bounds);
        }
        ToolState::Failed => {
            let (arm, width) = (3.2 * s, 1.5 * s);
            list.push(Op::Line { from: (cx - arm, cy - arm), to: (cx + arm, cy + arm), width, color: p.danger }, bounds);
            list.push(Op::Line { from: (cx - arm, cy + arm), to: (cx + arm, cy - arm), width, color: p.danger }, bounds);
        }
    }
}

/// A tool row: the disclosure triangle, its state, the verb, what it acts
/// on in mono, what it came to on the right; open, its body under it.
fn tool(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, tool: &ChatTool) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let row = PxRect::new(x - z.px(6.0), y, (w + z.px(6.0)) as u32, z.px(28.0) as u32);
    let action = Action::Card(tool.action);
    if let Some(fill) = cx.state_fill(action, None) {
        list.fill(row, fill);
    }
    let tri = z.px(7.0);
    let tri_rect = if tool.open { PxRect::new(x, row.y + (row.h as i32 - tri / 2 - 1) / 2, tri as u32, (tri / 2 + 1) as u32) } else { PxRect::new(x + 1, row.y + (row.h as i32 - tri) / 2, (tri / 2 + 1) as u32, tri as u32) };
    list.push(Op::Triangle { rect: tri_rect, down: tool.open, color: p.muted }, row);
    status_icon(list, (x + z.px(20.0)) as f32, row.y as f32 + row.h as f32 / 2.0, z.s, tool.state, &p, row);
    // The meta on the right first, then the verb and target in what's left.
    let meta_color = if tool.state == ToolState::Failed { p.danger } else { p.muted };
    let meta = cx.line(&tool.meta, Style::sans(z.caption, meta_color));
    let meta_x = row.right() - z.px(6.0) - meta.width.ceil() as i32;
    let meta_box = PxRect::from_edges(meta_x.max(row.x), row.y, row.right(), row.bottom());
    list.text(meta_box.x, row.y + ((row.h as f32 - meta.height) / 2.0).round() as i32, meta, meta_box);
    let words = PxRect::from_edges(x + z.px(32.0), row.y, meta_box.x - z.px(10.0), row.bottom());
    let after = cx.label(list, words, words.x, &tool.verb, Style::sans(z.label, p.ink).bold());
    if !tool.target.is_empty() {
        cx.label(list, words, after + z.px(6.0), &tool.target, Style::mono(z.code * 0.96, p.muted));
    }
    list.hit(row, action);
    let mut bottom = row.bottom();
    if tool.open && !tool.body.is_empty() {
        bottom = tool_body(cx, list, x + z.px(14.0), bottom + z.px(4.0), w - z.px(14.0), &tool.body, false);
    }
    bottom
}

/// What a tool did, or would do; `whole` wraps long lines, else they are
/// cut at the card's edge.
fn tool_body(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, body: &[ToolBody], whole: bool) -> i32 {
    let z = cx.z;
    let mut y = y;
    for (index, part) in body.iter().enumerate() {
        if index > 0 {
            y += z.px(8.0);
        }
        y = match part {
            ToolBody::Diff(diff) => diff_view(cx, list, x, y, w, &diff.path, &diff.hunks, whole),
            ToolBody::Output { lines, more } => output(cx, list, x, y, w, lines, *more, whole),
            ToolBody::Note(note) => prose(cx, list, x, y, w, &[(note.as_str(), Style::sans(z.label, cx.p.muted).italic())]),
        };
    }
    y
}

/// A diff card: the path on a header, each line with its old and new
/// numbers, its sign and its text in mono, added lines tinted purple and
/// removed ones danger, the changed words tinted stronger; hunks apart by
/// a dotted row. Lines are cut at the card's edge, or with `whole` wrapped.
#[allow(clippy::too_many_arguments)]
pub fn diff_view(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, path: &str, hunks: &[Vec<DiffLine>], whole: bool) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let head_h = z.px(24.0);
    let line_h = (z.code * 1.5).round() as i32;
    let ground = mix(p.dock, p.ground, 120);
    let numbers = Style::mono(z.caption * 0.95, mix(ground, p.muted, 170));
    let widest = hunks.iter().flatten().map(|line| line.old.max(line.new)).max().unwrap_or(0).max(1).to_string();
    let digit_w = cx.text.width(&widest, numbers).ceil() as i32;
    let num_w = digit_w + z.px(8.0);
    let sign_x = x + 2 * num_w + z.px(6.0);
    let text_x = sign_x + z.px(14.0);
    let text_right = x + w.max(1) - z.hair() as i32 - z.px(6.0);
    // Each line's text and how tall its row is.
    let texts: Vec<Vec<_>> = hunks
        .iter()
        .map(|hunk| {
            hunk.iter()
                .map(|line| {
                    let style = Style::mono(z.code, if line.change == Change::Same { mix(ground, p.ink, 190) } else { p.ink });
                    let shaped = if whole { cx.shape(&[(line.text.as_str(), style)], Some((text_right - text_x).max(1) as f32), 1.3) } else { cx.line(&line.text, style) };
                    let height = line_h.max(shaped.height.ceil() as i32 + z.px(3.0));
                    (shaped, if whole { height } else { line_h })
                })
                .collect()
        })
        .collect();
    let rows: i32 = texts.iter().flatten().map(|(_, height)| *height).sum::<i32>() + (hunks.len() as i32 - 1).max(0) * line_h;
    let card = PxRect::new(x, y, w.max(1) as u32, (head_h + rows + z.px(4.0)) as u32);
    list.fill(card, ground);
    list.outline(card, z.hair(), p.hair);
    let head = PxRect::new(card.x, card.y, card.w, head_h as u32);
    list.fill(head.intersect(card), mix(p.dock, p.ink, 10));
    list.fill(PxRect::new(card.x, head.bottom() - z.hair() as i32, card.w, z.hair()), p.hair);
    let inner = PxRect::from_edges(card.x + z.hair() as i32, card.y, card.right() - z.hair() as i32, card.bottom() - z.hair() as i32);
    cx.label(list, PxRect::from_edges(head.x + z.px(10.0), head.y, head.right() - z.px(10.0), head.bottom()), head.x + z.px(10.0), path, Style::mono(z.caption, p.muted));
    let mut row_y = head.bottom() + z.px(2.0);
    for (index, (hunk, texts)) in hunks.iter().zip(texts).enumerate() {
        if index > 0 {
            let row = PxRect::new(inner.x, row_y, inner.w, line_h as u32);
            list.tint(row, p.lift, 120);
            let dots = cx.line("\u{22EF}", Style::sans(z.caption, p.muted));
            list.text(text_x, row_y + ((line_h as f32 - dots.height) / 2.0).round() as i32, dots, row);
            row_y += line_h;
        }
        for (line, (text, height)) in hunk.iter().zip(texts) {
            let row = PxRect::new(inner.x, row_y, inner.w, height as u32);
            let (tint, sign, sign_color) = match line.change {
                Change::Add => (Some((p.purple, 44u8)), "+", p.purple_lit),
                Change::Del => (Some((p.danger, 38u8)), "\u{2212}", p.danger),
                Change::Same => (None, "", p.muted),
            };
            if let Some((color, alpha)) = tint {
                list.tint(row, color, alpha);
            }
            for (number, column) in [(line.old, 0), (line.new, 1)] {
                if number == 0 {
                    continue;
                }
                let shaped = cx.line(&number.to_string(), numbers);
                let nx = card.x + column * num_w + num_w - z.px(4.0) - shaped.width.ceil() as i32;
                list.text(nx, row_y + ((line_h as f32 - shaped.height) / 2.0).round() as i32, shaped, row);
            }
            if !sign.is_empty() {
                let shaped = cx.line(sign, Style::mono(z.code, sign_color));
                list.text(sign_x, row_y + ((line_h as f32 - shaped.height) / 2.0).round() as i32, shaped, row);
            }
            let text_box = PxRect::from_edges(text_x, row.y, text_right, row.bottom());
            let text_y = row_y + ((height as f32 - text.height) / 2.0).round() as i32;
            if let Some((color, _)) = tint {
                for &(from, to) in &line.lit {
                    for (x0, y0, x1, y1) in text.boxes(from as usize, to as usize) {
                        let lit = PxRect::from_edges(text_x + x0.round() as i32, text_y + y0.round() as i32, text_x + x1.round() as i32, text_y + y1.round() as i32);
                        list.push(Op::Tint(lit, color, 90), text_box);
                    }
                }
            }
            list.words(text_x, text_y, text, text_box);
            row_y += height;
        }
    }
    card.bottom()
}

/// A tool's output: its last lines in mono on a sunk block, how many came
/// before them on top. Lines are cut at the block's edge, or with `whole`
/// wrapped.
#[allow(clippy::too_many_arguments)]
pub fn output(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, lines: &[String], more: u32, whole: bool) -> i32 {
    let p = *cx.p;
    let z = cx.z;
    let pad = z.px(8.0);
    let line_h = (z.caption * 1.45).round() as i32;
    let style = Style::mono(z.caption, mix(p.dock, p.ink, 200));
    let width = (w - pad - z.px(12.0)).max(1) as f32;
    let texts: Vec<_> = lines
        .iter()
        .map(|text| {
            let shaped = if whole { cx.shape(&[(text.as_str(), style)], Some(width), 1.45) } else { cx.line(text, style) };
            let height = if whole { line_h.max(shaped.height.ceil() as i32) } else { line_h };
            (shaped, height)
        })
        .collect();
    let extra = i32::from(more > 0);
    let card = PxRect::new(x, y, w.max(1) as u32, (texts.iter().map(|(_, height)| height).sum::<i32>() + extra * line_h + 2 * pad) as u32);
    list.fill(card, mix(p.dock, p.ground, 170));
    list.fill(PxRect::new(card.x, card.y, z.px(2.0) as u32, card.h), p.lift);
    let inner = PxRect::from_edges(card.x + z.px(12.0), card.y + pad, card.right() - pad, card.bottom() - pad);
    let mut ty = inner.y;
    if more > 0 {
        let shaped = cx.line(&format!("\u{2026} {more} more lines"), Style::sans(z.caption, p.muted).italic());
        list.text(inner.x, ty, shaped, inner);
        ty += line_h;
    }
    for (shaped, height) in texts {
        list.words(inner.x, ty + ((height as f32 - shaped.height) / 2.0).round() as i32, shaped, inner);
        ty += height;
    }
    card.bottom()
}

/// The permission card: raised, an orange line on top, what is asked in
/// semibold, the risk, what the call would do in full, and with `answers`
/// the answers under it.
fn permission(cx: &mut Cx, list: &mut List, column: PxRect, y: i32, asked: &ChatAsk, answers: bool, open: bool) -> i32 {
    let z = cx.z;
    let pad = z.px(12.0);
    let (x, w) = (column.x, column.w as i32);
    let inner_w = w - 2 * pad;
    // Laid out into a list of its own first: the card's height is known
    // only after.
    let mut inside = List::default();
    let mut cy = y + pad + z.px(2.0);
    let p = *cx.p;
    cy = prose(cx, &mut inside, x + pad, cy, inner_w, &[(asked.question.as_str(), Style::sans(z.body, p.ink).bold())]);
    if let Some((level, words)) = &asked.risk {
        cy += z.px(4.0);
        let ink = if *level >= 3 { p.danger } else { p.orange };
        let badge_text = format!("Risk {level}");
        let shaped = cx.line(&badge_text, Style::sans(z.caption, ink).bold());
        let badge = PxRect::new(x + pad, cy, (shaped.width.ceil() as i32 + z.px(10.0)) as u32, z.px(18.0) as u32);
        inside.outline(badge, z.hair(), ink);
        inside.text(badge.x + z.px(5.0), badge.y + ((badge.h as f32 - shaped.height) / 2.0).round() as i32, shaped, badge);
        cy = prose(cx, &mut inside, badge.right() + z.px(8.0), cy, inner_w - badge.w as i32 - z.px(8.0), &[(words.as_str(), Style::sans(z.caption, p.muted))]).max(badge.bottom());
    }
    if !asked.body.is_empty() {
        cy = tool_body(cx, &mut inside, x + pad, cy + z.px(10.0), inner_w, &asked.body, true);
    }
    cy = if answers { self::answers(cx, &mut inside, x + pad, cy + z.px(12.0), inner_w, asked, open) } else { cy } + pad;
    let card = PxRect::new(x, y, w as u32, (cy - y) as u32);
    raise(cx, list, card, inside);
    card.bottom()
}

/// `inside` on a raised card with an orange line on top.
fn raise(cx: &mut Cx, list: &mut List, card: PxRect, inside: List) {
    let (p, z) = (*cx.p, cx.z);
    list.fill(card, mix(p.dock, p.ink, 18));
    list.outline(card, z.hair(), mix(p.dock, p.ink, 40));
    list.fill(PxRect::new(card.x, card.y, card.w, z.px(2.0) as u32), p.orange);
    // The inside's ops stay in the card.
    let first = list.items.len();
    list.words.extend(inside.words.iter().map(|index| first + index));
    for mut item in inside.items {
        item.bounds = item.bounds.intersect(card);
        list.items.push(item);
    }
    for (rect, action) in inside.hits {
        list.hit(rect.intersect(card), action);
    }
}

/// A permission card's answers as buttons with their keycaps (Enter answers
/// the chosen one, Tab moves it), `w` wide, those that allow muted until
/// the gate is `open`; returns their bottom.
fn answers(cx: &mut Cx, list: &mut List, x: i32, y: i32, w: i32, asked: &ChatAsk, open: bool) -> i32 {
    let (p, z) = (*cx.p, cx.z);
    let area = PxRect::from_edges(x, y, x + w, i32::MAX / 4);
    let gap = z.px(8.0);
    let (mut bx, mut cy, mut row_bottom) = (x, y, y);
    for option in &asked.options {
        let color = match option.kind {
            OptionKind::Reject => p.danger,
            _ if open => p.ink,
            _ => p.muted,
        };
        let keycap = option.chosen.then_some("\u{23CE}");
        // A button that would cross the card's edge goes to the next row.
        let probe = cx.button(&mut List::default(), 0, 0, keycap, &option.label, color, option.chosen, Action::Card(option.action), PxRect::new(0, 0, u32::MAX / 4, u32::MAX / 4));
        if bx > x && bx + probe.w as i32 > area.right() {
            bx = x;
            cy = row_bottom + gap;
        }
        let rect = cx.button(list, bx, cy, keycap, &option.label, color, option.chosen, Action::Card(option.action), area);
        row_bottom = row_bottom.max(rect.bottom());
        bx = rect.right() + gap;
    }
    let hint_row = PxRect::new(x, row_bottom + z.px(8.0), w.max(1) as u32, z.px(20.0) as u32);
    cx.hints(list, hint_row, &[("Tab".to_owned(), "next answer".to_owned())]);
    hint_row.bottom()
}
