// SPDX-License-Identifier: AGPL-3.0-only
//! The side chat as data (`zydra_proto::chat`, `Capability::CHAT_MODEL`):
//! what [`SideChat::draw`] paints, for a client that draws the chat with
//! widgets of its own. Built from the same state as the drawing (the tab
//! shown, the tool rows opened, the option Enter answers, the composer)
//! and carrying the same action ids, so a click the client sends back
//! goes through [`SideChat::action`] unchanged.

use zydra_proto::chat::{
    Change, ChatAsk, ChatBar, ChatBlock, ChatComposer, ChatDiff, ChatEntry, ChatModel, ChatOption, ChatPage, ChatSpan, ChatTab, ChatTool, DiffLine, OptionKind, PlanState, ToolBody,
    ToolState, span,
};
use zydra_ui::markdown::{self, Block};
use zydra_ui::{St, act};

use super::{CHAT_HINTS, EXAMPLES, K, SIDE_PANEL, SideChat, Tab, feed, settings};
use crate::chat::{Asked, Chat, Chats, Entry};
use crate::request::{self, Part};
use crate::transcript::{self, OUTPUT_SHOWN, RISKS, TK};
use crate::wire::{Media, Tool, ToolContent, ToolStatus};

/// Lines of one file's diff a model carries; the rest is said in a note.
const DIFF_LINES: usize = 400;
/// Lines of one part of a permission request a model carries.
const ASKED_LINES: usize = 1000;

impl SideChat {
    /// The side chat as data, as [`Self::draw`] would show it with the same
    /// arguments. Its `handle` is 0: the desktop sets its dock's. The
    /// oldest entries go until it fits a client's caps. `pictures` gives a
    /// ready picture of the rich output (and whether it plays) an image of
    /// the client's scene and returns its id, or 0 to show its words.
    pub fn model(&self, chats: &Chats, title: &dyn Fn(&str) -> Option<String>, harness: &str, sign_in: Option<&(String, String)>, pictures: &mut dyn FnMut(&Media, bool) -> u32) -> ChatModel {
        let chat = self.chat(chats);
        let running = chat.is_some_and(Chat::running);
        let page = if self.settings || self.tab == Tab::Feed { ChatPage::Drawn } else { ChatPage::Chat };
        let tabs = self
            .tabs(chats, title)
            .into_iter()
            .enumerate()
            .map(|(index, shown)| {
                let close = matches!(shown.tab, Tab::Window(_) | Tab::Run(_)).then(|| act(K::CloseTab as u8, index));
                ChatTab { shown: shown.tab == self.tab, label: shown.label, action: act(K::Tab as u8, index), close }
            })
            .collect();
        let chip = match (&self.tab, chat) {
            (Tab::Window(_), Some(chat)) => Some((crate::context::label_of(&chat.harness).to_owned(), act(K::Chip as u8, 0))),
            _ => None,
        };
        let hints: &[(&str, &str)] = if self.settings {
            &settings::HINTS
        } else if self.tab == Tab::Feed {
            &feed::HINTS
        } else {
            &CHAT_HINTS
        };
        let mut model = ChatModel {
            handle: 0,
            panel: SIDE_PANEL,
            page,
            tabs,
            stop: running.then(|| act(K::Stop as u8, 0)),
            gear: act(K::Gear as u8, 0),
            harness: harness.to_owned(),
            entries: Vec::new(),
            asked: None,
            working: chat.filter(|chat| chat.running()).map(|chat| ((if chat.asked.is_empty() { "Working" } else { "Waiting for you" }).to_owned(), "Ctrl+C".to_owned())),
            readout: chat.and_then(Chat::usage_words),
            composer: ChatComposer {
                text: self.composer.text().to_owned(),
                caret: u32::try_from(self.composer.cursor()).unwrap_or(u32::MAX),
                selection: None,
                placeholder: self.placeholder(chats, title, harness),
            },
            hints: hints.iter().map(|(keys, what)| ((*keys).to_owned(), (*what).to_owned())).collect(),
            focused: self.focused,
            chip,
        };
        if page == ChatPage::Chat {
            model.entries = self.entries(chats, chat, harness, sign_in, model.chip.is_some(), pictures);
            model.asked = chat.and_then(|chat| chat.asked.first()).zip(chat).map(|(asked, chat)| self.ask(&chat.id, asked));
        }
        trim(&mut model);
        model
    }

    /// Whether it shows a chat, not the settings or the Feed.
    pub fn shows_chat(&self) -> bool {
        !self.settings && self.tab != Tab::Feed
    }

    /// What the window that draws the model of `chats` itself shows of it: its
    /// own gate says what was read of the open request, this one that it is
    /// the request it was sent, long enough ago.
    pub fn handed_over(&self, chats: &Chats) -> crate::output::Sheet {
        let open = self.chat(chats).and_then(|chat| Some(self.gate.request(&chat.id, chat.asked.first()?)));
        crate::output::Sheet::whole(super::SIDE_PANEL, &self.gate, open)
    }

    /// The chat page's entries in the order [`Self::draw`] shows them: a
    /// demo's examples, the sign-in line, the transcript and Remember, or
    /// the hint while there is nothing (and no chip) yet.
    fn entries(&self, chats: &Chats, chat: Option<&Chat>, harness: &str, sign_in: Option<&(String, String)>, chip: bool, pictures: &mut dyn FnMut(&Media, bool) -> u32) -> Vec<ChatEntry> {
        let theme = zydra_ui::Theme::new(&zydra_desktop_paint::palette::Colors::DEFAULT);
        let mut entries = Vec::new();
        if self.example && self.tab == Tab::General && chat.is_none_or(|chat| chat.entries.is_empty()) {
            for (index, (head, text)) in EXAMPLES.iter().enumerate() {
                let open = self.opened.contains(&index);
                let mark = if open { "\u{25BE}" } else { "\u{25B8}" };
                entries.push(ChatEntry::Button { label: format!("{mark} Example \u{00B7} {head}"), action: act(K::Example as u8, index) });
                if open {
                    answer(&theme, text, None, &mut entries, pictures);
                }
            }
        }
        if let Some((state, label)) = sign_in.filter(|(state, _)| state == "unauthenticated" || state == "missing") {
            let (words, kind) = if state == "unauthenticated" { ("Sign in", K::SignIn) } else { ("Install", K::Install) };
            entries.push(ChatEntry::Hint(format!("Sign in with {harness}. {label}")));
            entries.push(ChatEntry::Button { label: format!("{harness} \u{25BE}"), action: act(K::Harness as u8, 0) });
            entries.push(ChatEntry::Button { label: words.to_owned(), action: act(kind as u8, 0) });
        }
        match chat {
            Some(chat) if !chat.entries.is_empty() => {
                for (index, entry) in chat.entries.iter().enumerate().filter(|(_, entry)| transcript::shows(entry)) {
                    self.entry(&theme, chat, index, entry, &mut entries, pictures);
                }
                if !chat.running() && matches!(chat.entries.last(), Some(Entry::End { .. })) && chats.slots.as_ref().is_some_and(|(slots, _)| slots.memory.is_some()) {
                    entries.push(ChatEntry::Button { label: "Remember".into(), action: act(K::Remember as u8, 0) });
                }
            }
            _ if entries.is_empty() && !chip => {
                let hint = match self.tab {
                    Tab::General => format!("Ask {harness} anything about this desktop."),
                    Tab::Feed => String::new(),
                    Tab::Run(_) => "This run's session has ended.".to_owned(),
                    Tab::Window(_) => "Ask about this window. It is sent as context once, when you press Enter.".to_owned(),
                };
                entries.push(ChatEntry::Hint(hint));
            }
            _ => {}
        }
        entries
    }

    /// Transcript entry `index` of `chat`, as one entry or (an answer with
    /// pictures) a few.
    fn entry(&self, theme: &zydra_ui::Theme, chat: &Chat, index: usize, entry: &Entry, out: &mut Vec<ChatEntry>, pictures: &mut dyn FnMut(&Media, bool) -> u32) {
        out.push(match entry {
            Entry::User { text, attached } => ChatEntry::User { text: text.clone(), attached: attached.clone() },
            Entry::Agent { text } => {
                answer(theme, text, Some((chat, &self.ui, index)), out, pictures);
                return;
            }
            Entry::Thought { .. } => ChatEntry::Thought,
            Entry::Tool { tool } => {
                let (verb, target) = transcript::verb_target(&tool.title);
                let open = transcript::is_open(&self.ui, tool);
                ChatEntry::Tool(ChatTool {
                    state: match tool.status {
                        ToolStatus::Pending => ToolState::Waiting,
                        ToolStatus::InProgress => ToolState::Running,
                        ToolStatus::Completed => ToolState::Done,
                        ToolStatus::Failed => ToolState::Failed,
                    },
                    verb: verb.to_owned(),
                    target: target.to_owned(),
                    meta: transcript::meta(self.ui.diffs(), tool),
                    open,
                    action: act(TK::Tool as u8, index),
                    body: if open { tool_body(self.ui.diffs(), tool) } else { Vec::new() },
                })
            }
            Entry::Plan { entries } => ChatEntry::Plan(
                entries
                    .iter()
                    .map(|entry| {
                        let state = match entry.status.as_str() {
                            "completed" => PlanState::Done,
                            "in_progress" => PlanState::Running,
                            _ => PlanState::Pending,
                        };
                        (entry.text.clone(), state)
                    })
                    .collect(),
            ),
            Entry::End { stop } => ChatEntry::Stopped(stop.replace('_', " ")),
            Entry::Note { text } => ChatEntry::Note(text.clone()),
            Entry::Error { text } => ChatEntry::Error(text.clone()),
            Entry::Download { id, name, size } => ChatEntry::Download {
                label: format!("\u{2913} {name}  {}", crate::text::size_words(*size)),
                action: act(TK::Download as u8, usize::try_from(*id).unwrap_or(usize::MAX)),
            },
        });
    }

    /// A permission request, its options with the transcript's option ids
    /// and the one Enter answers chosen.
    fn ask(&self, session: &str, asked: &Asked) -> ChatAsk {
        let ticket = self.gate.request(session, asked);
        let chosen = self.picked.of(ticket, asked);
        let options = asked
            .options
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                let kind = if choice.kind.starts_with("reject") {
                    OptionKind::Reject
                } else if choice.kind.starts_with("allow_always") {
                    OptionKind::Always
                } else {
                    OptionKind::Allow
                };
                ChatOption { label: choice.name.clone(), kind, action: transcript::option_id(ticket, index), chosen: index == chosen }
            })
            .collect();
        ChatAsk {
            question: crate::chat::question(asked),
            risk: asked.risk.map(|risk| (risk, RISKS[usize::from(risk.min(4))].to_owned())),
            body: asked_body(&request::asked(self.ui.diffs(), &asked.tool)),
            options,
        }
    }
}

/// A tool call's body as its open card shows it: its diffs (a cut one as
/// a note), its output's last lines, else what it was asked.
fn tool_body(diffs: &zydra_ui::diff::Diffs, tool: &Tool) -> Vec<ToolBody> {
    let mut body = Vec::new();
    for content in &tool.content {
        match content {
            ToolContent::Diff { path, old, new, cut: false } => {
                let diff = diffs.of(old.as_deref(), new);
                let (shown, dropped) = chat_diff(path, &diff, DIFF_LINES);
                body.push(ToolBody::Diff(shown));
                if !dropped.is_empty() {
                    body.push(ToolBody::Note(format!("{path}: {} more lines not shown here", dropped.len())));
                }
            }
            ToolContent::Diff { path, cut: true, .. } => body.push(ToolBody::Note(format!("{path}: too big to show here"))),
            ToolContent::Text { text, more } => body.push(output(text, *more)),
        }
    }
    if body.is_empty() {
        return asked_body(&request::asks(diffs, tool));
    }
    body
}

/// What a call asks as an open card shows it: `crate::request`'s parts,
/// whole.
fn asked_body(parts: &[Part]) -> Vec<ToolBody> {
    let mut body = Vec::new();
    for part in parts {
        match part {
            Part::Edit { path, diff } => {
                let (shown, more) = chat_diff(path, diff, ASKED_LINES);
                body.push(ToolBody::Diff(shown));
                if !more.is_empty() {
                    let sign = |line: &zydra_ui::diff::Line| match line.change {
                        zydra_ui::diff::Change::Same => ' ',
                        zydra_ui::diff::Change::Add => '+',
                        zydra_ui::diff::Change::Del => '-',
                    };
                    body.push(ToolBody::Output { lines: packed(more.into_iter().map(|line| format!("{}{}", sign(line), line.text)).collect()), more: 0 });
                }
            }
            Part::Said(_) | Part::Note(_) => body.push(ToolBody::Note(request::plain_lines(part).join("\n"))),
            _ => body.push(ToolBody::Output { lines: packed(request::plain_lines(part)), more: 0 }),
        }
    }
    body
}

/// A file's diff, its first `most` lines, and the lines after them.
fn chat_diff<'d>(path: &str, diff: &'d zydra_ui::diff::Diff, most: usize) -> (ChatDiff, Vec<&'d zydra_ui::diff::Line>) {
    let mut left = most;
    let mut dropped = Vec::new();
    let mut hunks = Vec::new();
    for hunk in &diff.hunks {
        let (kept, rest) = hunk.split_at(hunk.len().min(left));
        left -= kept.len();
        dropped.extend(rest);
        if !kept.is_empty() {
            hunks.push(kept.iter().cloned().map(diff_line).collect());
        }
    }
    (ChatDiff { path: path.to_owned(), hunks }, dropped)
}

/// `lines` as at most [`ASKED_LINES`], several on one where there are more
/// (a model holds only so many), so none is left out.
fn packed(lines: Vec<String>) -> Vec<String> {
    if lines.len() <= ASKED_LINES {
        return lines;
    }
    let each = lines.len().div_ceil(ASKED_LINES);
    lines.chunks(each).map(|lines| lines.join(" \u{21B5} ")).collect()
}

/// The last lines of `text` a card shows, and how many came before them.
fn output(text: &str, more: u32) -> ToolBody {
    let all: Vec<&str> = text.lines().collect();
    let skip = all.len().saturating_sub(OUTPUT_SHOWN);
    let more = more.saturating_add(u32::try_from(skip).unwrap_or(u32::MAX));
    ToolBody::Output { lines: all[skip..].iter().map(|line| (*line).to_owned()).collect(), more }
}

fn diff_line(line: zydra_ui::diff::Line) -> DiffLine {
    let number = |n: Option<usize>| n.map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX));
    DiffLine {
        change: match line.change {
            zydra_ui::diff::Change::Same => Change::Same,
            zydra_ui::diff::Change::Add => Change::Add,
            zydra_ui::diff::Change::Del => Change::Del,
        },
        old: number(line.old),
        new: number(line.new),
        lit: line.lit.iter().map(|range| (u32::try_from(range.start).unwrap_or(u32::MAX), u32::try_from(range.end).unwrap_or(u32::MAX))).collect(),
        text: line.text,
    }
}

/// An answer's Markdown as entries, split as the drawn chat splits it: its
/// blocks, and each picture as an entry of its own between them. With no
/// chat (an example) a picture is its caption.
fn answer(theme: &zydra_ui::Theme, text: &str, chat: Option<(&Chat, &zydra_ui::UiState, usize)>, out: &mut Vec<ChatEntry>, pictures: &mut dyn FnMut(&Media, bool) -> u32) {
    let mut blocks = Vec::new();
    let mut n = 0;
    for block in markdown::parse(text) {
        blocks.push(match block {
            Block::Heading(level, text) => ChatBlock::Heading(level, spans(theme, &text)),
            Block::Para(text) => ChatBlock::Para(spans(theme, &text)),
            Block::Item { depth, mark, text } => ChatBlock::Item { depth, mark, spans: spans(theme, &text) },
            Block::Code { lang, lines, .. } => ChatBlock::Code { lang, lines },
            Block::Quote(text) => ChatBlock::Quote(spans(theme, &text)),
            Block::Rule => ChatBlock::Rule,
            Block::Table { head, rows } => ChatBlock::Table { head, rows },
            Block::Gap => continue,
            Block::Chart(lines) => match zydra_ui::rich::chart(&lines) {
                Some(bars) => {
                    let most = bars.iter().map(|bar| bar.value).fold(0.0, f64::max);
                    let permille = |value: f64| if most > 0.0 { (value / most * 1000.0).round() as u16 } else { 0 };
                    ChatBlock::Chart(bars.into_iter().map(|bar| ChatBar { permille: permille(bar.value), label: bar.label, shown: bar.shown }).collect())
                }
                None => ChatBlock::Code { lang: "chart".into(), lines },
            },
            Block::Diff(lines) => {
                let (path, hunks) = zydra_ui::rich::unified(&lines);
                ChatBlock::Diff(ChatDiff { path, hunks: hunks.into_iter().map(|hunk| hunk.into_iter().map(diff_line).collect()).collect() })
            }
            Block::Media(media) => {
                if !blocks.is_empty() {
                    out.push(ChatEntry::Agent(std::mem::take(&mut blocks)));
                }
                out.push(picture(&media, chat, n, pictures));
                n += 1;
                continue;
            }
        });
    }
    if !blocks.is_empty() {
        out.push(ChatEntry::Agent(blocks));
    }
}

/// Picture `n` of answer `index` as the drawn chat shows it: its pixels
/// once agentd has it, its Load button while it is a URL, else a line
/// saying what it is.
fn picture(media: &zydra_ui::rich::MediaRef, chat: Option<(&Chat, &zydra_ui::UiState, usize)>, n: usize, pictures: &mut dyn FnMut(&Media, bool) -> u32) -> ChatEntry {
    use zydra_ui::rich::Shown;
    let mark = if media.video { "\u{25B6}" } else { "\u{25A3}" };
    let caption = if media.caption.is_empty() { media.src.clone() } else { media.caption.clone() };
    let Some((chat, ui, index)) = chat else { return ChatEntry::Note(format!("{mark} {caption}")) };
    let found = chat.media.get(&media.src);
    let action = transcript::media_id(index, n);
    match crate::rich_view::shown(ui, &media.src, found) {
        Shown::Ready { width, height, moving, playing } => {
            let image = found.map_or(0, |found| pictures(found, playing));
            let (hint, action) = match (moving, playing) {
                (false, _) => (String::new(), 0),
                (true, true) => ("click to pause".to_owned(), action),
                (true, false) => ("click to play".to_owned(), action),
            };
            ChatEntry::Media { image, width, height, alt: caption, hint, action }
        }
        Shown::Remote { host } => ChatEntry::Button { label: format!("Load {} from {host}", if media.video { "video" } else { "image" }), action },
        Shown::Dropped => ChatEntry::Button { label: format!("Show {} again: {caption}", if media.video { "video" } else { "image" }), action },
        Shown::Failed { note } => ChatEntry::Note(format!("{mark} {caption}: {note}")),
        Shown::Pending => ChatEntry::Note(format!("{mark} {caption} \u{2026}")),
    }
}

/// Inline Markdown as `markdown::inline` styles it over a plain base: code
/// takes a colour, a link a colour and an underline.
fn spans(theme: &zydra_ui::Theme, text: &str) -> Vec<ChatSpan> {
    markdown::inline(theme, text, St::default())
        .into_iter()
        .map(|(text, st)| {
            let mut style = 0;
            if st.bold {
                style |= span::BOLD;
            }
            if st.italic {
                style |= span::ITALIC;
            }
            if st.underline {
                style |= span::LINK;
            } else if st.fg.is_some() {
                style |= span::CODE;
            }
            ChatSpan { text, style }
        })
        .collect()
}

/// Drops the oldest entries (an eighth at a time) until the model fits a
/// client's caps; a permission request too big alone keeps only its words.
fn trim(model: &mut ChatModel) {
    while !model.fits() && !model.entries.is_empty() {
        let drop = (model.entries.len() / 8).max(1);
        model.entries.drain(..drop);
    }
    if !model.fits()
        && let Some(asked) = model.asked.as_mut()
    {
        asked.body = vec![ToolBody::Note("too big to show here".into())];
    }
}

#[cfg(test)]
mod tests;
