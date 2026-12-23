// SPDX-License-Identifier: AGPL-3.0-only
//! A session's transcript as `zydra-ui` widgets, shared by the side chat
//! and the prompt box: your messages raised with the accent's bar, the
//! agent's Markdown, tool calls as cards that fold (open by default when
//! they changed a file or failed) with their diffs and output, the plan,
//! notes and errors, downloads, a permission request as a card with what
//! the call would do, and the working line.
//!
//! The entries go in a [`List`], so a long session builds only what
//! shows; each entry's height is cached by its place and a revision of
//! what it shows.

use std::hash::{Hash, Hasher};

use zydra_ui::diff;
use zydra_ui::layout::*;
use zydra_ui::parts::{self, Cx, Kind, Status};
use zydra_ui::{St, act, split};

use crate::chat::{Asked, Chat, Entry};
use crate::gate::{Gate, Ticket};
use crate::request::{self, Request, Turn};
use crate::wire::{ToolContent, ToolStatus};

/// The kinds of the transcript's actions (`zydra_ui::act`); the screens'
/// own kinds stay below them.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TK {
    /// A tool card folds or opens: by entry.
    Tool = 48,
    /// A download button: by the offered file's id.
    Download,
    /// A picture or video of an answer: by entry and its place there
    /// (`media_id`). This and the [`MEDIA_KINDS`] - 1 kinds after it.
    Media = 64,
    /// A permission request's option: this and the 127 kinds after it hold
    /// which request it was drawn for ([`option_id`]).
    Option = 128,
}

/// What a click on one of the transcript's targets is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Entry `n`, a tool call, folds or opens.
    Toggle(usize),
    /// Option `option` of the request whose ticket is tagged `tag`.
    Option { tag: u32, option: usize },
    Download(u64),
    /// Picture `n` of entry `entry`, an answer.
    Media(usize, usize),
}

pub fn clicked(id: u32) -> Option<Act> {
    let (kind, index) = split(id);
    match kind {
        k if k == TK::Tool as u8 => Some(Act::Toggle(index)),
        k if k >= TK::Option as u8 => Some(Act::Option { tag: u32::from(k - TK::Option as u8) << 16 | (index >> 4) as u32, option: index & 0xF }),
        k if k == TK::Download as u8 => Some(Act::Download(index as u64)),
        k if (TK::Media as u8..TK::Media as u8 + MEDIA_KINDS).contains(&k) => Some(Act::Media(usize::from(k - TK::Media as u8) << 12 | index >> 8, index & 0xFF)),
        _ => None,
    }
}

/// Kinds the pictures take: an index alone holds 4,096 entries of 256
/// pictures, these 262,144.
const MEDIA_KINDS: u8 = 64;

/// The id of picture `n` of entry `entry`: its click, and the key the
/// desktop knows its pixels by. Past what an id holds it is 0, no action:
/// such a picture shows its words, never another's pixels.
pub fn media_id(entry: usize, n: usize) -> u32 {
    if n > 0xFF || entry >> 12 >= usize::from(MEDIA_KINDS) {
        return 0;
    }
    act(TK::Media as u8 + (entry >> 12) as u8, (entry & 0xFFF) << 8 | n)
}

/// The bits of a ticket's tag an option's id carries.
pub const OPTION_TAG: u32 = 0x7F_FFFF;

/// The id of option `n` of the request `ticket` is of: a click on it is for
/// that request alone. Past the 16th an option has none, and is answered with
/// the keys.
pub fn option_id(ticket: Ticket, n: usize) -> u32 {
    if n > 0xF {
        return 0;
    }
    let tag = ticket.tag() & OPTION_TAG;
    act(TK::Option as u8 + (tag >> 16) as u8, (tag as usize & 0xFFFF) << 4 | n)
}

/// The state key of tool card `tool` (folded or opened against its
/// default).
pub fn tool_key(tool: &str) -> u64 {
    zydra_ui::key(&["tool", tool])
}

/// A tool card is open unless toggled: it changed a file or failed.
fn opens_by_default(tool: &crate::wire::Tool) -> bool {
    tool.status == ToolStatus::Failed || tool.content.iter().any(|content| matches!(content, ToolContent::Diff { cut: false, .. }))
}

pub fn is_open(ui: &zydra_ui::UiState, tool: &crate::wire::Tool) -> bool {
    opens_by_default(tool) != ui.is_open(tool_key(&tool.id))
}

/// A revision of what entry `entry` shows: its height is measured again
/// when it changes.
fn revision(cx: Cx<'_>, index: usize, entry: &Entry) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    match entry {
        Entry::Agent { text } | Entry::Thought { text } | Entry::Note { text } | Entry::Error { text } => text.len().hash(&mut hash),
        Entry::User { text, attached } => (text.len(), attached.len()).hash(&mut hash),
        Entry::Tool { tool } => {
            (tool.title.len(), tool.status as u8, tool.content.len(), is_open(cx.ui, tool), cx.lit(act(TK::Tool as u8, index))).hash(&mut hash);
            for content in &tool.content {
                match content {
                    ToolContent::Diff { new, old, .. } => (new.len(), old.as_ref().map(String::len)).hash(&mut hash),
                    ToolContent::Text { text, more } => (text.len(), more).hash(&mut hash),
                }
            }
        }
        Entry::Plan { entries } => {
            for entry in entries {
                (entry.text.len(), entry.status.len()).hash(&mut hash);
            }
        }
        Entry::End { stop } => stop.hash(&mut hash),
        Entry::Download { id, .. } => id.hash(&mut hash),
    }
    hash.finish()
}

/// A tool's verb and what it acts on, from its title.
pub(crate) fn verb_target(title: &str) -> (&str, &str) {
    match title.split_once(' ') {
        Some((verb, target)) if verb.len() <= 12 => (verb, target),
        _ => (title, ""),
    }
}

/// What a tool call came to, said short.
pub(crate) fn meta(diffs: &diff::Diffs, tool: &crate::wire::Tool) -> String {
    match tool.status {
        ToolStatus::Failed => return "failed".into(),
        ToolStatus::InProgress | ToolStatus::Pending if tool.content.is_empty() => return "running".into(),
        _ => {}
    }
    let mut words = Vec::new();
    for content in &tool.content {
        match content {
            ToolContent::Diff { old, new, cut: false, .. } => {
                let diff = diffs.of(old.as_deref(), new);
                words.push(format!("+{} \u{2212}{}", diff.added, diff.removed));
            }
            ToolContent::Diff { cut: true, .. } => words.push("too big to show".into()),
            ToolContent::Text { text, more } => words.push(format!("{} lines", text.lines().count() + *more as usize)),
        }
    }
    words.join(" \u{00B7} ")
}

/// Output lines a tool card shows, at most.
pub(crate) const OUTPUT_SHOWN: usize = 12;

/// A tool call's body: its diffs, its output, else what it was asked.
fn body<'a>(cx: Cx<'a>, tool: &'a crate::wire::Tool) -> El<'a> {
    let t = cx.t;
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    let diffs = tool.content.iter().filter(|content| matches!(content, ToolContent::Diff { .. })).count();
    for content in &tool.content {
        match content {
            ToolContent::Diff { path, old, new, cut: false } => items.push(auto(parts::diff_view(t, path, cx.ui.diffs().of(old.as_deref(), new), diffs > 1, false))),
            ToolContent::Diff { path, cut: true, .. } => items.push(auto(line(vec![sp(format!("{path}: too big to show here"), St::fg(t.muted).italic())]))),
            ToolContent::Text { text, more } => items.push(auto(parts::output(t, text, *more, OUTPUT_SHOWN))),
        }
    }
    if items.is_empty() && !tool.detail.is_empty() {
        items.push(auto(request::view(t, request::asks(cx.ui.diffs(), tool))));
    }
    col(items)
}

fn status(tool: &crate::wire::Tool) -> Status {
    match tool.status {
        ToolStatus::Completed => Status::Done,
        ToolStatus::Failed => Status::Failed,
        ToolStatus::InProgress => Status::Running,
        ToolStatus::Pending => Status::Waiting,
    }
}

/// Entry `index` of a transcript as a widget.
pub fn entry<'a>(cx: Cx<'a>, index: usize, entry: &'a Entry, media: &'a std::collections::HashMap<String, crate::wire::Media>) -> El<'a> {
    let t = cx.t;
    match entry {
        Entry::User { text, attached } => parts::message(t, zydra_ui::markdown::render(t, text), attached),
        Entry::Agent { text } => {
            let shown = |src: &str| crate::rich_view::shown(cx.ui, src, media.get(src));
            let action = |n: usize| media_id(index, n);
            let pictures = zydra_ui::rich::Pictures { shown: &shown, action: &action, count: std::cell::Cell::new(0) };
            frame(zydra_ui::markdown::render_with(t, text, &pictures)).pad(0, 0, 0, 1).el()
        }
        Entry::Thought { .. } => line(vec![sp("\u{2026} thought", St::fg(t.muted).italic())]),
        Entry::Tool { tool } => {
            let (verb, target) = verb_target(&tool.title);
            let id = act(TK::Tool as u8, index);
            let open = is_open(cx.ui, tool).then(|| body(cx, tool));
            parts::tool(cx, status(tool), verb, target, &meta(cx.ui.diffs(), tool), open, id, act(TK::Tool as u8, 0))
        }
        Entry::Plan { entries } => col(entries
            .iter()
            .map(|entry| {
                let (mark, ink) = match entry.status.as_str() {
                    "completed" => ("\u{2611}", t.ok),
                    "in_progress" => ("\u{25D4}", t.accent),
                    _ => ("\u{2610}", t.muted),
                };
                auto(hanging(vec![sp(format!("{mark} "), St::fg(ink)), sp(entry.text.clone(), St::fg(if entry.status == "completed" { t.muted } else { t.text }))], 2))
            })
            .collect()),
        Entry::End { stop } => line(vec![sp(format!("Stopped ({})", stop.replace('_', " ")), St::fg(t.muted).italic())]),
        Entry::Note { text } => para(vec![sp(text.clone(), St::fg(t.muted).italic())]),
        Entry::Error { text } => frame(para(vec![sp(text.clone(), St::fg(t.danger))])).border(Border::Edge(t.danger, "\u{258E}")).pad(0, 0, 0, 1).el(),
        Entry::Download { id, name, size } => {
            let label = format!("\u{2913} {name}  {}", crate::text::size_words(*size));
            let action = act(TK::Download as u8, usize::try_from(*id).unwrap_or(usize::MAX));
            row(vec![auto(parts::button(cx, &label, Kind::Primary, action, action))])
        }
    }
}

/// Whether an entry shows at all.
pub(crate) fn shows(entry: &Entry) -> bool {
    !matches!(entry, Entry::End { stop } if stop == "end_turn")
}

/// Entries `from..` of `chat` as a lazily built list, a blank row between
/// them.
pub fn list<'a>(cx: Cx<'a>, chat: &'a Chat, from: usize) -> El<'a> {
    let items = chat
        .entries
        .iter()
        .enumerate()
        .skip(from)
        .filter(|(_, e)| shows(e))
        .map(|(index, e)| {
            // An answer's height changes as its pictures resolve.
            let pictures = if matches!(e, Entry::Agent { .. }) { crate::rich_view::revision(cx.ui, &chat.media) } else { 0 };
            Lazy { key: (index as u64, revision(cx, index, e) ^ pictures), build: Box::new(move || entry(cx, index, e, &chat.media)) }
        })
        .collect();
    Box::new(List { items, gap: 1, heights: cx.ui.heights() })
}

/// What each risk level covers (ZPKM v2 spec 7.1), as a request shows it.
pub(crate) const RISKS: [&str; 5] = ["reads inside ~/notes.", "writes inside ~/notes.", "reads elsewhere or runs a command.", "may send data off this machine.", "destructive or can't be undone."];

/// A permission request: what asks, its risk, what the call would do (its
/// input first, `crate::request`) and the options as buttons. `chosen` is
/// the option Enter answers. One that allows is muted until the gate would
/// take it.
pub(crate) fn permission<'a>(cx: Cx<'a>, gate: &Gate, ticket: Ticket, asked: &'a Asked, chosen: usize) -> Request<'a> {
    let t = cx.t;
    let mut head = vec![fill(para(vec![sp(crate::chat::question(asked), St::fg(t.text).bold())]))];
    if let Some(risk) = asked.risk {
        let ink = if risk >= 3 { t.danger } else { t.warning };
        head.push(auto(parts::badge(t, &format!("risk {risk}"), ink, t.raised)));
    }
    let mut items: Vec<(Sz, El<'a>)> = vec![auto(row(head))];
    if let Some(risk) = asked.risk {
        items.push(auto(para(vec![sp(format!("Risk {risk} of 4: {}", RISKS[usize::from(risk.min(4))]), St::fg(t.muted))])));
    }
    let group = option_id(ticket, 0);
    let open = gate.open(ticket);
    let buttons: Vec<El<'a>> = asked
        .options
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let kind = if choice.kind.starts_with("reject") {
                Kind::Danger
            } else if !open {
                Kind::Waiting
            } else if index == chosen {
                Kind::Primary
            } else {
                Kind::Plain
            };
            parts::button(cx, &choice.name, kind, option_id(ticket, index), group)
        })
        .collect();
    let body = request::view(t, request::asked(cx.ui.diffs(), &asked.tool));
    Request::new(cx, asked.request, ticket, col(items), body, Box::new(Flow { items: buttons, gap: 1 }))
}

/// `body` (a chat, scrolled from its end under `key`) with `chat`'s first
/// open request under it, in sight wherever the chat is scrolled to.
pub(crate) fn turn<'a>(cx: Cx<'a>, body: El<'a>, key: u64, chat: Option<&'a Chat>, gate: &Gate, picked: &request::Picked) -> Turn<'a> {
    let request = chat.and_then(|chat| Some((chat, chat.asked.first()?))).map(|(chat, asked)| {
        let ticket = gate.request(&chat.id, asked);
        permission(cx, gate, ticket, asked, picked.of(ticket, asked))
    });
    Turn { chat: body, key, scrolled: cx.ui.scroll(key), request, thumb: cx.t.faint }
}

/// The working line while a turn runs: waiting for you while a request
/// is open, else working; `Esc` or `Ctrl+C` stops it, as `stop` says.
pub fn working<'a>(cx: Cx<'a>, chat: &Chat, stop: &str) -> El<'a> {
    let t = cx.t;
    let words = if chat.asked.is_empty() { "Working" } else { "Waiting for you" };
    // The stop key as the status bar's keycaps, as the hints under it are.
    parts::working(t, 3, words, parts::hints(t, &[(stop, "stop")]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pictures_id_names_it_in_any_entry_or_nothing() {
        for (entry, n) in [(0, 0), (0, 255), (4095, 3), (4096, 0), (100_000, 7), (262_143, 255)] {
            assert_eq!(clicked(media_id(entry, n)), Some(Act::Media(entry, n)));
        }
        // An option's id names its request and itself.
        let gate = Gate::default();
        for n in [0, 7, 15] {
            let ticket = gate.ticket(n);
            assert_eq!(clicked(option_id(ticket, n)), Some(Act::Option { tag: ticket.tag() & OPTION_TAG, option: n }));
        }
        assert_eq!(option_id(gate.ticket(1), 16), 0);
        assert_eq!((media_id(0, 256), media_id(262_144, 0), clicked(0)), (0, 0, None));
    }
}
