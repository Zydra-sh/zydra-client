// SPDX-License-Identifier: AGPL-3.0-only
//! The agent chat as data ([`crate::Capability::CHAT_MODEL`]): what the
//! desktop's side chat shows, for a client that draws it with widgets of
//! its own (the native window) instead of the drawn cell rows of
//! [`crate::provider::ProviderOp::Dock`].
//!
//! It travels as [`crate::provider::ProviderOp::Chat`] under the dock's
//! handle, next to the dock's drawn panel, whenever what the chat shows
//! changes. It is built from `zydra-agent-ui`'s transcript (`chat::Entry`,
//! `wire::Tool`), with what the desktop decided already applied: which
//! tool rows are open, the agent's Markdown split into blocks, diffs as
//! hunks with their line numbers and changed words, the composer's text
//! and caret. The client lays it out and scrolls it itself.
//!
//! Every click goes back as the desktop's own action ids:
//! `Provider::CardAction { window: Some(handle), panel, action }` with the
//! model's `panel` and the `action` of the tab, button, option or tool row
//! clicked. Keys and text go as the dock's `Provider::Input`, as for the
//! drawn dock. A page the model does not describe (the Feed, the agent
//! settings: [`ChatPage::Drawn`]) shows as the dock's drawn panel.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// Entries a model holds at most, and the elements of all its other lists
/// together (tabs, blocks, spans, lines, table cells, options); a client's
/// mirror refuses a model past one.
pub const MAX_ENTRIES: usize = 2048;
pub const MAX_ITEMS: usize = 16384;
/// Bytes of text one model holds at most, all strings together.
pub const MAX_TEXT: usize = 4 << 20;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatModel {
    /// The dock's handle ([`crate::provider::dock_handle`]).
    pub handle: u32,
    /// The panel a click names in its `CardAction`.
    pub panel: u32,
    /// What the dock shows: the transcript, or a page drawn as cells.
    pub page: ChatPage,
    pub tabs: Vec<ChatTab>,
    /// Stop the running turn: shown while one runs.
    pub stop: Option<u32>,
    /// The agent settings open (the gear).
    pub gear: u32,
    /// The harness the shown tab talks to, as named ("Claude Code").
    pub harness: String,
    /// A window session's harness chip: its label and the action that moves
    /// the session to the next harness.
    pub chip: Option<(String, u32)>,
    /// The transcript, oldest first.
    pub entries: Vec<ChatEntry>,
    /// The first open permission request.
    pub asked: Option<ChatAsk>,
    /// While a turn runs: "Working", "Waiting for you"; and the keys that
    /// stop it.
    pub working: Option<(String, String)>,
    /// The context and cost readout ("12% · $0.03"), where the harness
    /// reports them.
    pub readout: Option<String>,
    pub composer: ChatComposer,
    /// The key hints under the chat: keys, then what they do.
    pub hints: Vec<(String, String)>,
    /// The chat has the keys.
    pub focused: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChatPage {
    /// The transcript and the composer, as this model says.
    #[default]
    Chat,
    /// A page this model does not describe: the client shows the dock's
    /// drawn panel.
    Drawn,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatTab {
    pub label: String,
    pub shown: bool,
    pub action: u32,
    /// Its close button, for a tab that closes.
    pub close: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChatEntry {
    /// Your message and what was attached to it ("window text, 16 lines").
    User { text: String, attached: Vec<String> },
    /// The agent's Markdown, as blocks.
    Agent(Vec<ChatBlock>),
    /// A thought, folded to a word.
    Thought,
    Tool(ChatTool),
    /// The plan: each item's text and state.
    Plan(Vec<(String, PlanState)>),
    /// A note from the desktop (muted).
    Note(String),
    Error(String),
    /// The turn stopped other than at its end ("cancelled").
    Stopped(String),
    /// A file the agent offered: its label and the download action.
    Download { label: String, action: u32 },
    /// A button of the chat's own (Remember, Sign in, Install).
    Button { label: String, action: u32 },
    /// What shows while a tab has nothing yet, or a sign-in line.
    Hint(String),
    /// A picture from the rich output: the provider scene's image of it
    /// (`ProviderSnapshot::images`; 0 while it has none, which shows its
    /// words in its place), its size in px, its caption, what a click on
    /// it does (`hint`, "click to pause") and the action that does it (0:
    /// none).
    Media { image: u32, width: u32, height: u32, alt: String, hint: String, action: u32 },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum PlanState {
    #[default]
    Pending,
    Running,
    Done,
}

/// A block of the agent's Markdown.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChatBlock {
    Heading(u8, Vec<ChatSpan>),
    Para(Vec<ChatSpan>),
    /// A list item: depth (0 first), its mark ("•", "3."), its text.
    Item { depth: u8, mark: String, spans: Vec<ChatSpan> },
    /// Fenced code: its language and lines.
    Code { lang: String, lines: Vec<String> },
    Quote(Vec<ChatSpan>),
    Rule,
    Table { head: Vec<String>, rows: Vec<Vec<String>> },
    /// A ```chart block's bars.
    Chart(Vec<ChatBar>),
    /// A ```diff block, drawn as a tool's diff card.
    Diff(ChatDiff),
}

/// One bar of a chart: its label, its value as written ("12 ms"), and its
/// length in thousandths of the largest value's.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatBar {
    pub label: String,
    pub shown: String,
    pub permille: u16,
}

/// Inline text and its [`span`] style bits.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatSpan {
    pub text: String,
    pub style: u8,
}

/// [`ChatSpan::style`] bits.
pub mod span {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 2;
    /// Inline `code`: monospace.
    pub const CODE: u8 = 4;
    /// A link's text (never followed from the chat).
    pub const LINK: u8 = 8;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolState {
    #[default]
    Waiting,
    Running,
    Done,
    Failed,
}

/// A tool call's row: its state, verb ("Edit"), what it acts on, what it
/// came to ("+2 −1", "5 lines"), whether it is open, the action that folds
/// or opens it, and its body (shown open).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatTool {
    pub state: ToolState,
    pub verb: String,
    pub target: String,
    pub meta: String,
    pub open: bool,
    pub action: u32,
    pub body: Vec<ToolBody>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolBody {
    Diff(ChatDiff),
    /// The output's last lines and how many more came before them.
    Output { lines: Vec<String>, more: u32 },
    /// A line about it in place of a body ("too big to show here").
    Note(String),
}

/// A file's change: its path and hunks of lines.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatDiff {
    pub path: String,
    pub hunks: Vec<Vec<DiffLine>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Change {
    #[default]
    Same,
    Add,
    Del,
}

/// One line of a diff: its numbers in the old and new text (0: none), its
/// text and the byte ranges of the words that changed.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DiffLine {
    pub change: Change,
    pub old: u32,
    pub new: u32,
    pub text: String,
    pub lit: Vec<(u32, u32)>,
}

/// A permission request: what it asks, its risk (a job's, 0 to 4) and
/// what that means, what the call would do, and the answers.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatAsk {
    pub question: String,
    pub risk: Option<(u8, String)>,
    pub body: Vec<ToolBody>,
    pub options: Vec<ChatOption>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatOption {
    pub label: String,
    pub kind: OptionKind,
    pub action: u32,
    /// Enter answers with it.
    pub chosen: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum OptionKind {
    #[default]
    Allow,
    Always,
    Reject,
}

/// The message being written: its text, the caret and the selection as
/// byte offsets, what shows while it is empty.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatComposer {
    pub text: String,
    pub caret: u32,
    pub selection: Option<(u32, u32)>,
    pub placeholder: String,
}

/// What a model holds, against its caps: the elements of its lists (an
/// empty string or list costs a client memory too) and its bytes of text.
#[derive(Default)]
struct Held {
    items: usize,
    text: usize,
}

impl Held {
    fn text(&mut self, text: &str) {
        self.text += text.len();
    }

    fn texts(&mut self, texts: &[String]) {
        self.items += texts.len();
        texts.iter().for_each(|text| self.text(text));
    }

    fn pairs(&mut self, pairs: &[(String, String)]) {
        self.items += pairs.len();
        for (first, second) in pairs {
            self.text(first);
            self.text(second);
        }
    }

    fn spans(&mut self, spans: &[ChatSpan]) {
        self.items += spans.len();
        spans.iter().for_each(|span| self.text(&span.text));
    }

    fn diff(&mut self, ChatDiff { path, hunks }: &ChatDiff) {
        self.text(path);
        self.items += hunks.len();
        for line in hunks.iter().flatten() {
            self.items += 1 + line.lit.len();
            self.text(&line.text);
        }
    }

    fn body(&mut self, body: &[ToolBody]) {
        self.items += body.len();
        for part in body {
            match part {
                ToolBody::Diff(diff) => self.diff(diff),
                ToolBody::Output { lines, more: _ } => self.texts(lines),
                ToolBody::Note(note) => self.text(note),
            }
        }
    }

    fn block(&mut self, block: &ChatBlock) {
        match block {
            ChatBlock::Heading(_, spans) | ChatBlock::Para(spans) | ChatBlock::Quote(spans) => self.spans(spans),
            ChatBlock::Item { depth: _, mark, spans } => {
                self.text(mark);
                self.spans(spans);
            }
            ChatBlock::Code { lang, lines } => {
                self.text(lang);
                self.texts(lines);
            }
            ChatBlock::Rule => {}
            ChatBlock::Table { head, rows } => {
                self.texts(head);
                self.items += rows.len();
                rows.iter().for_each(|row| self.texts(row));
            }
            ChatBlock::Chart(bars) => {
                self.items += bars.len();
                for ChatBar { label, shown, permille: _ } in bars {
                    self.text(label);
                    self.text(shown);
                }
            }
            ChatBlock::Diff(diff) => self.diff(diff),
        }
    }

    fn entry(&mut self, entry: &ChatEntry) {
        match entry {
            ChatEntry::User { text, attached } => {
                self.text(text);
                self.texts(attached);
            }
            ChatEntry::Agent(blocks) => {
                self.items += blocks.len();
                blocks.iter().for_each(|block| self.block(block));
            }
            ChatEntry::Thought => {}
            ChatEntry::Tool(ChatTool { state: _, verb, target, meta, open: _, action: _, body }) => {
                self.text(verb);
                self.text(target);
                self.text(meta);
                self.body(body);
            }
            ChatEntry::Plan(plan) => {
                self.items += plan.len();
                plan.iter().for_each(|(text, _)| self.text(text));
            }
            ChatEntry::Note(text) | ChatEntry::Error(text) | ChatEntry::Stopped(text) | ChatEntry::Hint(text) => self.text(text),
            ChatEntry::Download { label, action: _ } | ChatEntry::Button { label, action: _ } => self.text(label),
            ChatEntry::Media { image: _, width: _, height: _, alt, hint, action: _ } => {
                self.text(alt);
                self.text(hint);
            }
        }
    }

    fn ask(&mut self, ChatAsk { question, risk, body, options }: &ChatAsk) {
        self.text(question);
        if let Some((_, words)) = risk {
            self.text(words);
        }
        self.body(body);
        self.items += options.len();
        options.iter().for_each(|option| self.text(&option.label));
    }
}

impl ChatModel {
    /// Within the caps a client's mirror holds: everything in it counts.
    pub fn fits(&self) -> bool {
        // Named one by one, so a new field is counted too.
        let Self { handle: _, panel: _, page: _, tabs, stop: _, gear: _, harness, chip, entries, asked, working, readout, composer, hints, focused: _ } = self;
        let ChatComposer { text, caret: _, selection: _, placeholder } = composer;
        let mut held = Held::default();
        held.items += tabs.len();
        tabs.iter().for_each(|tab| held.text(&tab.label));
        held.pairs(hints);
        held.text(harness);
        held.text(text);
        held.text(placeholder);
        if let Some((label, _)) = chip {
            held.text(label);
        }
        if let Some((words, keys)) = working {
            held.text(words);
            held.text(keys);
        }
        if let Some(readout) = readout {
            held.text(readout);
        }
        entries.iter().for_each(|entry| held.entry(entry));
        if let Some(asked) = asked {
            held.ask(asked);
        }
        entries.len() <= MAX_ENTRIES && held.items <= MAX_ITEMS && held.text <= MAX_TEXT
    }
}
