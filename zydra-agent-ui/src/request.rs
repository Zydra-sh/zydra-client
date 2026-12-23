// SPDX-License-Identifier: AGPL-3.0-only
//! What a tool call would do, read from its raw input ([`asks`]), and the
//! card that asks you about it ([`Request`]).
//!
//! The input comes first, whole: what the agent or its adapter says about
//! the call (its title, its description) never stands in for it, since a
//! page it read may have written that. Line ends show, a character that
//! would hide shows by its name, and what doesn't fit scrolls between the
//! question and the answers, with the rows still hidden counted.

use std::sync::Arc;

use serde_json::Value;
use zydra_proto::input::Key;
use zydra_ui::diff::{Change, Diff, Diffs};
use zydra_ui::layout::*;
use zydra_ui::parts::{self, Cx};
use zydra_ui::theme::Theme;
use zydra_ui::surface::Extent;
use zydra_ui::{Rect, St, Surface, W};

use crate::chat::{Asked, Chat};
use crate::gate::{Answer, By, Gate, Ticket, Verdict, allows};
use crate::text::exact;
use crate::wire::{Tool, ToolContent};

/// One part of what a call asks, in the order a card shows them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    /// A command, as the shell gets it.
    Command(String),
    Edit { path: String, diff: Arc<Diff> },
    Path(String),
    Address(String),
    Field { key: String, value: String },
    /// An input that is no JSON object, as it came.
    Raw(String),
    /// What the agent or its adapter says about the call.
    Said(String),
    /// What the card itself says.
    Note(String),
}

/// Where a file's new and old text are in an edit's input: Claude Code's
/// Edit and Write (which takes `file_text` and `file_content` too) and
/// NotebookEdit.
const NEW_TEXT: [&str; 5] = ["new_string", "content", "file_text", "file_content", "new_source"];
const PATHS: [&str; 4] = ["file_path", "path", "abs_path", "notebook_path"];
/// Codex's own bookkeeping in an approval's input: what it calls the call,
/// and its reading of the command shown whole above.
const CODEX: [&str; 6] = ["call_id", "turn_id", "approval_id", "started_at_ms", "parsed_cmd", "available_decisions"];

/// What `tool`'s raw input asks for: a command, an edit as its diff, a
/// path, a URL, then every other field. Nothing of it is left out but
/// nulls and [`CODEX`].
pub(crate) fn asks(diffs: &Diffs, tool: &Tool) -> Vec<Part> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&tool.detail) else {
        return if tool.detail.is_empty() { Vec::new() } else { vec![Part::Raw(exact(&tool.detail))] };
    };
    // JSON holds a control character as an escape: the strings are made
    // visible once they are read.
    let text = |key: &str| map.get(key).and_then(Value::as_str).map(exact);
    let mut parts = Vec::new();
    let mut shown: Vec<&str> = Vec::new();
    match tool.kind.as_str() {
        "edit" => {
            if let Some(edits) = map.get("changes").and_then(changes) {
                parts.extend(edits);
                shown.push("changes");
            } else if let Some(path) = PATHS.into_iter().find(|key| text(key).is_some())
                && let Some(new) = NEW_TEXT.into_iter().find(|key| text(key).is_some())
            {
                let old = (new == "new_string").then(|| text("old_string")).flatten();
                parts.push(Part::Edit { path: text(path).unwrap_or_default(), diff: diffs.of(old.as_deref(), &text(new).unwrap_or_default()) });
                shown.extend([path, new]);
                if old.is_some() {
                    shown.push("old_string");
                }
            }
        }
        "fetch" => {
            if let Some(url) = text("url") {
                parts.push(Part::Address(url));
                shown.push("url");
            }
        }
        // Codex calls a command that only reads "read" or "search".
        "execute" | "read" | "search" | "delete" | "move" => {
            if let Some((key, command)) = ["command", "cmd"].into_iter().find_map(|key| Some((key, command(map.get(key)?)?))) {
                parts.push(Part::Command(command));
                shown.push(key);
            }
        }
        _ => {}
    }
    if parts.is_empty()
        && let Some(key) = PATHS.into_iter().find(|key| text(key).is_some())
    {
        parts.push(Part::Path(text(key).unwrap_or_default()));
        shown.push(key);
    }
    let codex = !shown.is_empty() && map.contains_key("call_id") && map.contains_key("turn_id");
    for (key, value) in &map {
        if shown.contains(&key.as_str()) || value.is_null() || codex && CODEX.contains(&key.as_str()) {
            continue;
        }
        let value = match value {
            Value::String(text) => exact(text),
            other => exact(&other.to_string()),
        };
        parts.push(Part::Field { key: exact(key), value });
    }
    parts
}

/// Everything permission request `tool` has to say: its input, what its
/// content adds, and whether any of it is missing.
pub(crate) fn asked(diffs: &Diffs, tool: &Tool) -> Vec<Part> {
    let mut parts = asks(diffs, tool);
    for content in &tool.content {
        let part = match content {
            ToolContent::Diff { path, old, new, cut: false } => {
                let diff = diffs.of(old.as_deref().map(exact).as_deref(), &exact(new));
                if parts.iter().any(|part| matches!(part, Part::Edit { diff: shown, .. } if same_change(shown, &diff))) {
                    continue;
                }
                Part::Edit { path: exact(path), diff }
            }
            ToolContent::Diff { path, cut: true, .. } => {
                if parts.iter().any(|part| matches!(part, Part::Edit { path: shown, .. } if *shown == exact(path))) {
                    continue;
                }
                Part::Note(format!("{}: too big to show here", exact(path)))
            }
            ToolContent::Text { text, more } => {
                if *more == 0 && parts.iter().any(|part| matches!(part, Part::Field { value, .. } if value.trim() == exact(text).trim())) {
                    continue;
                }
                Part::Said(if *more > 0 { format!("\u{2026} {more} more lines\n{}", exact(text)) } else { exact(text) })
            }
        };
        parts.push(part);
    }
    if parts.is_empty() {
        parts.push(Part::Note("The agent sent no input with this call.".into()));
    }
    // The command says all the title does, cut or not. A title the question
    // shortened shows whole, else.
    let title = if tool.title_cut > Some(0) { tool.title.rsplit_once('\u{2026}').map_or("", |(title, _)| title) } else { &tool.title };
    let title = exact(title);
    let said = parts.iter().any(|part| matches!(part, Part::Command(command) if *command == title || tool.title_cut > Some(0) && command.starts_with(title.as_str())));
    if !said && crate::chat::in_question(&tool.title) != tool.title {
        parts.push(Part::Field { key: "title".into(), value: exact(&tool.title) });
    }
    match tool.title_cut.map(|cut| if said { 0 } else { cut }).zip(tool.detail_cut) {
        Some((0, 0)) => {}
        Some((title, detail)) => parts.push(Part::Note(format!("{} more bytes not shown.", title.saturating_add(detail)))),
        // An older agentd cut without saying so.
        None => parts.push(Part::Note("This request may not be shown in full.".into())),
    }
    if !whole(tool) {
        parts.push(Part::Note("What you can't read here can only be refused.".into()));
    }
    parts
}

/// The bytes an agentd that didn't count what it left out cut an input at.
const UNCOUNTED: usize = 4000;

/// Whether all `tool` would do is in it. If not, its request can only be
/// refused.
pub(crate) fn whole(tool: &Tool) -> bool {
    if tool.detail_cut.map_or(tool.detail.len() >= UNCOUNTED, |cut| cut > 0) {
        return false;
    }
    // An edit too big for the call's content, where its input has it.
    let missing: Vec<String> = tool.content.iter().filter_map(|content| match content {
        ToolContent::Diff { path, cut: true, .. } => Some(exact(path)),
        _ => None,
    }).collect();
    missing.is_empty() || {
        let parts = asks(&Diffs::default(), tool);
        missing.iter().all(|path| parts.iter().any(|part| matches!(part, Part::Edit { path: shown, .. } if shown == path)))
    }
}

/// All request `tool` says as plain text, for a page that has no widgets (a
/// phone's), edits as their changed lines; and whether that is all of it.
pub fn plain(tool: &Tool) -> (String, bool) {
    let mut out = String::new();
    for part in asked(&Diffs::default(), tool) {
        if !out.is_empty() {
            out.push('\n');
        }
        match &part {
            Part::Command(_) => {
                let lines = plain_lines(&part).join("\n");
                out.push_str(lines.strip_prefix("$ ").unwrap_or(&lines));
                // What follows is not a line of it.
                out.push('\n');
            }
            Part::Edit { path, diff } => {
                out.push_str(path);
                out.push(':');
                for (index, hunk) in diff.hunks.iter().enumerate() {
                    if index > 0 {
                        out.push_str("\n\u{2026}");
                    }
                    for line in hunk {
                        let sign = match line.change {
                            Change::Add => '+',
                            Change::Del => '-',
                            Change::Same => ' ',
                        };
                        out.push('\n');
                        out.push(sign);
                        out.push_str(&line.text);
                    }
                }
            }
            _ => out.push_str(&plain_lines(&part).join("\n")),
        }
    }
    out.truncate(out.trim_end_matches('\n').len());
    (out, whole(tool))
}

/// The same lines removed and added, whatever is around them.
fn same_change(a: &Diff, b: &Diff) -> bool {
    fn changed(diff: &Diff) -> impl Iterator<Item = (Change, &str)> {
        diff.hunks.iter().flatten().filter(|line| line.change != Change::Same).map(|line| (line.change, line.text.as_str()))
    }
    changed(a).eq(changed(b))
}

/// A Codex patch approval's `changes`: each file added, deleted or updated
/// with a unified diff. `None` when one is anything else.
fn changes(value: &Value) -> Option<Vec<Part>> {
    let files = value.as_object().filter(|files| !files.is_empty())?;
    files
        .iter()
        .map(|(path, change)| {
            let text = |key: &str| change[key].as_str().map(exact);
            let (diff, to) = match change["type"].as_str()? {
                "add" => (Diff::new(zydra_ui::diff::diff(None, &text("content")?, 0)), None),
                "delete" => (Diff::new(zydra_ui::diff::diff(Some(&text("content")?), "", 0)), None),
                "update" => {
                    let lines: Vec<String> = text("unified_diff")?.lines().map(str::to_owned).collect();
                    (Diff::new(zydra_ui::rich::unified(&lines).1), text("move_path"))
                }
                _ => return None,
            };
            let path = exact(path);
            Some(Part::Edit { path: to.map_or(path.clone(), |to| format!("{path} \u{2192} {to}")), diff: Arc::new(diff) })
        })
        .collect()
}

/// A command from an input's `command` or `cmd`: a string as it is, an argv
/// quoted as a shell would need it. Only the system's own shells are left
/// out in front of their script: `/tmp/bash -c ls` is not `ls`.
fn command(value: &Value) -> Option<String> {
    match value {
        Value::String(command) => Some(exact(command)),
        Value::Array(argv) => {
            let argv: Vec<&str> = argv.iter().map(Value::as_str).collect::<Option<_>>()?;
            match argv.as_slice() {
                [] => None,
                [shell, "-c" | "-lc", script] if system_shell(shell) => Some(exact(script)),
                _ => Some(argv.iter().map(|word| exact(&quoted(word))).collect::<Vec<_>>().join(" ")),
            }
        }
        _ => None,
    }
}

fn system_shell(path: &str) -> bool {
    let name = ["/bin/", "/usr/bin/", "/run/current-system/sw/bin/"].iter().find_map(|dir| path.strip_prefix(dir)).unwrap_or(path);
    matches!(name, "sh" | "bash" | "zsh")
}

fn quoted(word: &str) -> String {
    let plain = !word.is_empty() && word.chars().all(|char| char.is_ascii_alphanumeric() || "-_./=:@%+,".contains(char));
    if plain { word.to_owned() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

/// Blank lines in a row that show as one line saying how many.
const BLANKS: usize = 4;

/// `text`'s lines, a long run of blank ones (which would push what follows
/// out of view) as `None` with its length.
fn lines_of(text: &str) -> Vec<Result<&str, usize>> {
    let mut out: Vec<Result<&str, usize>> = Vec::new();
    let mut blanks = 0;
    // `split`, not `lines`: a trailing line end is part of what runs.
    for line in text.split('\n') {
        if line.trim().is_empty() {
            blanks += 1;
        } else {
            blanks = 0;
        }
        match blanks {
            BLANKS => {
                out.truncate(out.len() + 1 - BLANKS);
                out.push(Err(BLANKS));
            }
            n if n > BLANKS => *out.last_mut().expect("a run") = Err(n),
            _ => out.push(Ok(line)),
        }
    }
    out
}

fn blank_words(n: usize) -> String {
    format!("\u{22EF} {n} blank lines")
}

/// The mark of a line's end where another follows: a row without it goes on
/// in the next one.
const LINE_END: &str = " \u{21B5}";

/// `parts` as one column.
pub(crate) fn view<'a>(t: &Theme, parts: Vec<Part>) -> El<'a> {
    let muted = St::fg(t.muted);
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    for part in parts {
        match part {
            Part::Command(command) => items.push(auto(shell(t, &command))),
            Part::Edit { path, diff } => items.push(auto(parts::diff_view(t, &path, diff, true, true))),
            Part::Path(path) => items.push(auto(para(vec![sp(path, St::fg(t.text).bold())]))),
            Part::Address(url) => items.push(auto(address(t, &url))),
            Part::Field { key, value } if value.contains('\n') => {
                items.push(auto(para(vec![sp(format!("{key}:"), muted)])));
                items.push(auto(block(t, &value)));
            }
            Part::Field { key, value } => {
                let hang = tw(&key).saturating_add(2);
                items.push(auto(hanging(vec![sp(format!("{key}: "), muted), sp(value, St::fg(t.text))], if hang > 16 { 2 } else { hang })));
            }
            Part::Raw(text) => items.push(auto(block(t, &text))),
            Part::Said(text) => items.push(auto(Box::new(Text::new(text.lines().map(|line| vec![sp(line, muted.italic())]).collect(), Wrap::Words, 0)))),
            Part::Note(text) => items.push(auto(para(vec![sp(text, muted.italic())]))),
        }
    }
    col(items)
}

/// Text sunk into the panel, wrapped, none of it cut.
fn block(t: &Theme, text: &str) -> El<'static> {
    let lines = lines_of(text)
        .into_iter()
        .map(|line| match line {
            Ok(line) => vec![sp(line, St::fg(t.text))],
            Err(blanks) => vec![sp(blank_words(blanks), St::fg(t.muted).italic())],
        })
        .collect();
    frame(Box::new(Text::new(lines, Wrap::Words, 2))).bg(t.sunken).pad(0, 1, 0, 1).el()
}

/// A command as a sunk shell line: `$`, then the script in shell colours,
/// wrapped rows two columns in, each line's end marked.
fn shell(t: &Theme, command: &str) -> El<'static> {
    let mut lexer = zydra_ui::syntax::Lexer::new(zydra_ui::syntax::Lang::Sh);
    let lines = lines_of(command);
    let last = lines.len() - 1;
    let lines = lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let mut spans = vec![sp(if index == 0 { "$ " } else { "  " }, St::fg(t.muted))];
            match line {
                Ok(text) => {
                    spans.extend(lexer.line(text).into_iter().map(|(range, tok)| sp(&text[range], zydra_ui::syntax::style(t, tok))));
                    if index < last {
                        spans.push(sp(LINE_END, St::fg(t.muted)));
                    }
                }
                Err(blanks) => spans.push(sp(blank_words(blanks), St::fg(t.muted).italic())),
            }
            spans
        })
        .collect();
    frame(Box::new(Text::new(lines, Wrap::Words, 2))).bg(t.sunken).pad(0, 1, 0, 1).el()
}

/// A URL with its host in bold, the scheme and path muted.
fn address(t: &Theme, url: &str) -> El<'static> {
    let (scheme, rest) = url.split_once("://").map_or(("", url), |(scheme, rest)| (scheme, rest));
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let mut spans = Vec::new();
    if !scheme.is_empty() {
        spans.push(sp(format!("{scheme}://"), St::fg(t.muted)));
    }
    spans.push(sp(&rest[..end], St::fg(t.text).bold()));
    spans.push(sp(&rest[end..], St::fg(t.muted)));
    para(spans)
}

/// `part` as its lines, whole, for a client that draws them with widgets of
/// its own.
pub(crate) fn plain_lines(part: &Part) -> Vec<String> {
    let (first, text) = match part {
        Part::Command(text) => ("$ ".to_owned(), text.as_str()),
        Part::Field { key, value } if value.contains('\n') => (format!("{key}:\n"), value.as_str()),
        Part::Field { key, value } => (format!("{key}: "), value.as_str()),
        Part::Path(text) | Part::Address(text) | Part::Raw(text) | Part::Said(text) | Part::Note(text) => (String::new(), text.as_str()),
        Part::Edit { .. } => return Vec::new(),
    };
    let whole = format!("{first}{text}");
    let lines = lines_of(&whole);
    let last = lines.len() - 1;
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| match line {
            Ok(line) if matches!(part, Part::Command(_)) && index < last => format!("{line}{LINE_END}"),
            Ok(line) => line.to_owned(),
            Err(blanks) => blank_words(blanks),
        })
        .collect()
}

/// The scroll region of request `request`'s input: each request opens at
/// its start.
pub(crate) fn scroll_key(request: u64) -> u64 {
    REGION << 32 | request & 0xFFFF_FFFF
}

const REGION: u64 = 0x5A41_534B;

/// PageUp, PageDown and the wheel while a request may be open: `rows` up
/// (negative: down) through the chat and, under it, the request's input, as
/// if they were one region. The input never moves by more than it shows, so
/// no row of it is passed over.
pub(crate) fn scroll(ui: &mut zydra_ui::UiState, chat: u64, rows: i32) {
    let input = ui.region(|key| key >> 32 == REGION);
    match input.filter(|input| if rows > 0 { ui.scroll(*input) > 0 } else { ui.scroll(chat) == 0 }) {
        Some(input) => {
            let page = ui.extent(input).map_or(1, |extent| extent.shown.saturating_sub(1).clamp(1, 1000)) as i32;
            ui.scroll_by(input, (-rows).clamp(-page, page));
        }
        None => ui.scroll_by(chat, rows),
    }
}

/// Shows the next part of `ticket` not read yet in scroll region `region`:
/// its first unread row on top, under the last one read.
pub(crate) fn page(gate: &Gate, ui: &mut zydra_ui::UiState, region: u64, ticket: Ticket) {
    let Some(extent) = ui.extent(region) else { return };
    let to = match gate.drawn(ticket) {
        Some((from, to)) => {
            let kept = u32::from(to - from > 1);
            (extent.at + gate.read(ticket)).saturating_sub(from + kept)
        }
        None => extent.at.saturating_add(extent.shown.saturating_sub(1).max(1)),
    };
    ui.scroll_to(region, to);
    gate.acted();
}

/// The option Enter answers, of the request it was picked for: another
/// request starts at its first. A refusal stays the choice when its request
/// grows; an answer that allows doesn't.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Picked(Option<Choice>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Choice {
    ticket: u64,
    request: u64,
    option: usize,
    /// The refusal's id.
    refuses: Option<String>,
}

impl Picked {
    fn new(ticket: Ticket, asked: &Asked, option: usize) -> Self {
        let refuses = asked.options.get(option).filter(|choice| !allows(&choice.kind)).map(|choice| choice.id.clone());
        Self(Some(Choice { ticket: ticket.key(), request: asked.request, option, refuses }))
    }

    pub fn of(&self, ticket: Ticket, asked: &Asked) -> usize {
        let Some(picked) = self.0.as_ref().filter(|picked| picked.request == asked.request) else { return 0 };
        if picked.ticket == ticket.key() {
            return picked.option.min(asked.options.len().saturating_sub(1));
        }
        let refusal = |choice: &crate::wire::Choice| Some(&choice.id) == picked.refuses.as_ref() && !allows(&choice.kind);
        asked.options.iter().position(refusal).unwrap_or(0)
    }
}

/// What a key or a click did to the open request.
pub(crate) enum Did {
    /// Another option, another page, or nothing it may do yet.
    Changed,
    Answer(Answer),
}

/// A key while `chat`'s first request is open and no message is written:
/// Tab and the arrows pick an option, Enter answers with it.
pub(crate) fn key(gate: &Gate, ui: &mut zydra_ui::UiState, picked: &mut Picked, chat: Option<&Chat>, key: &Key) -> Option<Did> {
    let chat = chat?;
    let asked = chat.asked.first()?;
    if key.mods != 0 {
        return None;
    }
    let ticket = gate.request(&chat.id, asked);
    let (now, count) = (picked.of(ticket, asked), asked.options.len().max(1));
    let next = match key.key.as_str() {
        "Tab" | "ArrowRight" => (now + 1) % count,
        "ArrowLeft" => (now + count - 1) % count,
        "Enter" => return Some(answer(gate, ui, picked, &chat.id, asked, By::Key(key.action), now)),
        _ => return None,
    };
    *picked = Picked::new(ticket, asked, next);
    ui.focus = Some(crate::transcript::option_id(ticket, next));
    Some(Did::Changed)
}

/// A click on option `option` as it was drawn for the ticket tagged `tag`.
pub(crate) fn click(gate: &Gate, ui: &mut zydra_ui::UiState, picked: &mut Picked, chat: Option<&Chat>, tag: u32, option: usize) -> Option<Did> {
    let chat = chat?;
    let asked = chat.asked.first()?;
    let mask = crate::transcript::OPTION_TAG;
    // One that refuses what was there when it was made does so.
    if gate.request(&chat.id, asked).tag() & mask != tag
        && let Some(answer) = gate.late_refusal(tag, mask, option, &chat.id, &chat.asked)
    {
        return Some(Did::Answer(answer));
    }
    Some(answer(gate, ui, picked, &chat.id, asked, By::Click { tag, mask }, option))
}

fn answer(gate: &Gate, ui: &mut zydra_ui::UiState, picked: &mut Picked, session: &str, asked: &Asked, by: By, option: usize) -> Did {
    match gate.answer(by, session, asked, option) {
        Ok(answer) => {
            ui.focus = None;
            *picked = Picked::default();
            Did::Answer(answer)
        }
        Err(verdict) => {
            if verdict == Verdict::Unread {
                page(gate, ui, scroll_key(asked.request), gate.request(session, asked));
            }
            Did::Changed
        }
    }
}

/// Rows of the input that show, at least, before a sheet grows for them.
const START: u32 = 4;

/// A permission request as a card: the question and the answers always
/// show, the input between them scrolls when it is taller than the room.
pub struct Request<'a> {
    pub(crate) head: El<'a>,
    pub(crate) body: El<'a>,
    pub(crate) options: El<'a>,
    pub(crate) key: u64,
    pub(crate) ticket: Ticket,
    /// Rows the input is scrolled down.
    pub(crate) scrolled: u32,
    pub(crate) t: Theme,
}

impl<'a> Request<'a> {
    pub(crate) fn new(cx: Cx<'_>, request: u64, ticket: Ticket, head: El<'a>, body: El<'a>, options: El<'a>) -> Self {
        let key = scroll_key(request);
        Self { head, body, options, key, ticket, scrolled: cx.ui.scroll(key), t: *cx.t }
    }

    /// The columns inside: the bar and a column of padding on the left,
    /// one on the right.
    fn inner(w: u16) -> u16 {
        w.saturating_sub(3)
    }

    /// The rows it needs to show the question, the start of the input and
    /// the answers.
    pub(crate) fn least(&self, w: u16) -> u32 {
        let w = Self::inner(w);
        self.head.height(w) + self.body.height(w).min(START) + self.options.height(w) + 2
    }

    /// Tells the gate which rows of the part at `r` show, `head`, `body` or
    /// `options` (0 to 2) of a card `w` wide inside: all three are the
    /// request, the row between two of them with the outer one. `widths` are
    /// the columns each is laid out in.
    fn watch(&self, s: &mut Surface, w: u16, widths: [u16; 3], part: usize, r: Rect, scrolls: bool) {
        let rows = [self.head.height(widths[0]) + 1, self.body.height(widths[1]), self.options.height(widths[2]) + 1];
        s.watch((self.ticket.key(), w), Rect::new(r.x, r.y - i32::from(part == 2), r.w, rows[part]), rows[..part].iter().sum(), rows.iter().sum(), scrolls);
    }

    /// All of it from the top of `r`.
    fn whole(&self, s: &mut Surface, w: u16, r: Rect) {
        let mut y = r.y;
        for (index, part) in [&self.head, &self.body, &self.options].into_iter().enumerate() {
            let at = Rect::new(r.x, y, r.w, part.height(r.w));
            self.watch(s, w, [r.w; 3], index, at, true);
            if at.overlaps(&s.clip()) {
                s.push_clip(at);
                part.paint(s, at);
                s.pop_clip();
            }
            y = down(y, at.h.saturating_add(1));
        }
    }
}

impl W for Request<'_> {
    fn height(&self, w: u16) -> u32 {
        let w = Self::inner(w);
        [&self.head, &self.body, &self.options].iter().map(|part| part.height(w)).fold(2, u32::saturating_add)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let t = &self.t;
        s.fill(r, t.raised);
        for y in r.y..r.bottom() {
            s.put(r.x, y, "\u{258E}", St::fg(t.warning), 1);
        }
        let inside = r.inset(0, 1, 0, 2);
        s.push_clip(inside);
        if self.height(r.w) <= r.h {
            s.scrolls.push((self.key, Extent { most: 0, shown: r.h, at: 0 }));
            self.whole(s, inside.w, inside);
            s.pop_clip();
            return;
        }
        let (head, options) = (self.head.height(inside.w), self.options.height(inside.w));
        let pin = Pin::Top(self.scrolled);
        // Where the input scrolls; the rows around it say what is hidden.
        let view = match r.h.checked_sub(head + options + 2) {
            Some(room) if room >= 2 => {
                struct Body<'b, 'a>(&'b Request<'a>, [u16; 3]);
                impl W for Body<'_, '_> {
                    fn height(&self, w: u16) -> u32 {
                        self.0.body.height(w)
                    }
                    fn paint(&self, s: &mut Surface, r: Rect) {
                        self.0.watch(s, self.1[0], self.1, 1, r, true);
                        self.0.body.paint(s, r);
                    }
                }
                let view = Rect::new(inside.x, down(inside.y, head + 1), inside.w, room);
                let top = Rect::new(inside.x, inside.y, inside.w, head);
                // The body's last column is the scroll thumb's.
                let widths = [inside.w, inside.w.saturating_sub(1), inside.w];
                self.watch(s, inside.w, widths, 0, top, false);
                self.head.paint(s, top);
                viewport(s, view, &Body(self, widths), self.key, pin, Some(t.faint));
                let bottom = Rect::new(inside.x, down(view.bottom(), 1), inside.w, options);
                self.watch(s, inside.w, widths, 2, bottom, false);
                self.options.paint(s, bottom);
                view
            }
            // Not even that much room: the whole card scrolls.
            _ => {
                struct Whole<'b, 'a>(&'b Request<'a>, u16);
                impl W for Whole<'_, '_> {
                    fn height(&self, w: u16) -> u32 {
                        self.0.height(w.saturating_add(3))
                    }
                    fn paint(&self, s: &mut Surface, r: Rect) {
                        self.0.whole(s, self.1, r);
                    }
                }
                let view = Rect::new(inside.x, inside.y, inside.w, r.h.saturating_sub(1));
                viewport(s, view, &Whole(self, inside.w), self.key, pin, Some(t.faint));
                view
            }
        };
        let most = s.scrolls.last().map_or(0, |(_, extent)| extent.most);
        let above = self.scrolled.min(most);
        let words = |n: u32| if n == 1 { "row" } else { "rows" };
        if above > 0 && view.y > inside.y {
            s.put(inside.x, view.y - 1, &format!("\u{2191} {above} {} above", words(above)), St::fg(t.muted), inside.w);
        }
        let below = most - above;
        if below > 0 {
            s.put(inside.x, view.bottom(), &format!("\u{2193} {below} more {} below, Enter or PageDown", if below == 1 { "line" } else { "lines" }), St::fg(t.warning).bold(), inside.w);
        }
        s.pop_clip();
    }
}

/// A chat scrolled from its end, and under it the open request, which keeps
/// its place whatever the chat is scrolled to.
pub(crate) struct Turn<'a> {
    pub chat: El<'a>,
    pub key: u64,
    /// Rows the chat is scrolled up.
    pub scrolled: u32,
    pub request: Option<Request<'a>>,
    pub thumb: zydra_ui::Rgb,
}

impl Turn<'_> {
    /// The column at the right is the scroll thumb's.
    fn inner(w: u16) -> u16 {
        w.saturating_sub(1)
    }

    /// The rows the request can't do without.
    pub fn least(&self, w: u16) -> u32 {
        self.request.as_ref().map_or(0, |request| request.least(Self::inner(w)))
    }
}

impl W for Turn<'_> {
    fn height(&self, w: u16) -> u32 {
        let w = Self::inner(w);
        let chat = self.chat.height(w);
        self.request.as_ref().map_or(chat, |request| chat.saturating_add(u32::from(chat > 0)).saturating_add(request.height(w)))
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let chat = |s: &mut Surface, h: u32| viewport(s, Rect::new(r.x, r.y, r.w, h), &*self.chat, self.key, Pin::Bottom(self.scrolled), Some(self.thumb));
        let Some(request) = &self.request else { return chat(s, r.h) };
        let w = Self::inner(r.w);
        let tall = self.chat.height(w);
        let gap = u32::from(tall > 0);
        let want = request.height(w);
        let height = if tall.saturating_add(gap).saturating_add(want) <= r.h {
            want
        } else {
            // The chat keeps a quarter of a tall panel, nothing of a sheet.
            let kept = if r.h < 16 { 0 } else { (tall + gap).min(r.h / 4) };
            want.min((r.h - kept).max(request.least(w))).min(r.h)
        };
        let above = (r.h - height).saturating_sub(gap).min(tall);
        if above > 0 {
            chat(s, above);
        }
        let top = if above > 0 { above + gap } else { 0 };
        request.paint(s, Rect::new(r.x, down(r.y, top), w, height));
    }
}
