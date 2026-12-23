// SPDX-License-Identifier: AGPL-3.0-only
//! What the desktop knows of agentd's sessions: each session's transcript
//! (chunks joined into entries), its state, and the permission requests
//! waiting for an answer. The prompt box and the side chat draw from it.

use crate::text::visible;
use crate::wire::{Choice, FromAgentd, Item, Job, PlanEntry, Run, State, Tool, ToolContent, ToolStatus};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    User { text: String, attached: Vec<String> },
    Agent { text: String },
    Thought { text: String },
    Tool { tool: Tool },
    Plan { entries: Vec<PlanEntry> },
    End { stop: String },
    Note { text: String },
    Error { text: String },
    /// A file the agent offered (`offer_file`): a download button.
    Download { id: u64, name: String, size: u64 },
}

/// A permission request waiting for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub request: u64,
    /// How often its call changed while it was open.
    pub revision: u32,
    pub tool: Tool,
    pub options: Vec<Choice>,
    /// A job session's request: its risk level, 0 to 4 (ZPKM v2 spec 7.1).
    pub risk: Option<u8>,
    /// A job session's request: when agentd refuses it unanswered, unix
    /// seconds (`FromAgentd::Permission::expires`).
    pub expires: Option<i64>,
}

/// A job waiting for your approval, as agentd asked: the card is drawn
/// from these fields, never from the agent's words about them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub job: String,
    pub hash: String,
    pub title: String,
    /// The heading as approved would read.
    pub text: String,
    pub tools: Vec<String>,
    /// A plain diff against the text you last approved.
    pub change: Option<String>,
}

/// Runs the Feed tab keeps, at most.
pub const MAX_RUNS: usize = 200;
/// Requests from other machines the Feed tab keeps, at most.
pub const MAX_REQUESTS: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chat {
    pub id: String,
    pub window: Option<String>,
    pub title: String,
    pub harness: String,
    pub state: State,
    pub entries: Vec<Entry>,
    pub asked: Vec<Asked>,
    /// The session's latest `Item::Usage`: tokens used, the window's size,
    /// the cost so far.
    pub usage: Option<(u64, u64, Option<String>)>,
    /// What each picture or video its answers reference came to, by
    /// `src` as written (`zydra_ui::rich`).
    pub media: std::collections::HashMap<String, crate::wire::Media>,
}

impl Chat {
    /// Entries since your last message: the turn the prompt box shows.
    pub fn last_turn(&self) -> &[Entry] {
        let start = self.entries.iter().rposition(|entry| matches!(entry, Entry::User { .. })).map_or(0, |index| index + 1);
        &self.entries[start..]
    }

    pub fn running(&self) -> bool {
        matches!(self.state, State::Running | State::Starting)
    }

    /// How full the session's context is and what it cost, short
    /// (`27% · $0.05`), once the agent said.
    pub fn usage_words(&self) -> Option<String> {
        let (used, size, cost) = self.usage.as_ref()?;
        let mut words = if *size > 0 { format!("{}%", used.saturating_mul(100) / size) } else { String::new() };
        if let Some(cost) = cost {
            if !words.is_empty() {
                words.push_str(" \u{00B7} ");
            }
            words.push_str(cost);
        }
        (!words.is_empty()).then_some(words)
    }

    /// A request's tool call as an update of the one the transcript has
    /// (ACP: what a request leaves out is as the call said): Codex asks
    /// about a file change with its title and paths alone.
    fn completed(&self, asked: Tool) -> Tool {
        let known = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool { tool } if tool.id == asked.id => Some(tool),
            _ => None,
        });
        let Some(known) = known.filter(|_| asked.content.is_empty()) else { return asked };
        let input = |detail: &str| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(detail).is_ok_and(|input| !input.is_empty());
        let mut whole = Tool { content: known.content.clone(), ..asked };
        if !input(&whole.detail) && input(&known.detail) {
            whole.detail.clone_from(&known.detail);
            whole.detail_cut = known.detail_cut;
        }
        whole
    }

    fn push(&mut self, item: Item) {
        match item {
            Item::User { text, attached } => self.entries.push(Entry::User { text: visible(&text), attached }),
            Item::Text { text } => match self.entries.last_mut() {
                Some(Entry::Agent { text: last }) => last.push_str(&visible(&text)),
                _ => self.entries.push(Entry::Agent { text: visible(&text) }),
            },
            Item::Thought { text } => match self.entries.last_mut() {
                Some(Entry::Thought { text: last }) => last.push_str(&visible(&text)),
                _ => self.entries.push(Entry::Thought { text: visible(&text) }),
            },
            Item::Tool { tool } => self.entries.push(Entry::Tool { tool: shown(tool) }),
            Item::ToolUpdate { id, status, title, content } => {
                let found = self.entries.iter_mut().rev().find_map(|entry| match entry {
                    Entry::Tool { tool } if tool.id == id => Some(tool),
                    _ => None,
                });
                if let Some(tool) = found {
                    if let Some(status) = status {
                        tool.status = status;
                    }
                    if let Some(title) = title {
                        tool.title = tool_title(&title);
                    }
                    if let Some(content) = content {
                        tool.content = content.into_iter().map(shown_content).collect();
                    }
                }
            }
            Item::Plan { entries } => {
                let entries = entries.into_iter().map(|entry| PlanEntry { text: visible(&entry.text), status: entry.status }).collect();
                match self.entries.iter_mut().rev().take_while(|entry| !matches!(entry, Entry::User { .. })).find(|entry| matches!(entry, Entry::Plan { .. })) {
                    Some(Entry::Plan { entries: last }) => *last = entries,
                    _ => self.entries.push(Entry::Plan { entries }),
                }
            }
            Item::TurnEnd { stop } => self.entries.push(Entry::End { stop }),
            Item::Note { text } => self.entries.push(Entry::Note { text: visible(&text) }),
            Item::Usage { used, size, cost } => self.usage = Some((used, size, cost.map(|cost| visible(&cost)))),
        }
    }
}

fn shown(tool: Tool) -> Tool {
    let content = tool.content.into_iter().map(shown_content).collect();
    Tool { title: tool_title(&tool.title), detail: visible(&tool.detail), kind: visible(&tool.kind), content, ..tool }
}

/// The answers a request for `tool` takes: only the refusals where some of
/// what it would do is missing.
fn answers(tool: &Tool, options: Vec<Choice>) -> Vec<Choice> {
    let whole = crate::request::whole(tool);
    options.into_iter().filter(|choice| whole || !crate::gate::allows(&choice.kind)).collect()
}

/// A tool's title as plain words: Claude Code names a shell command as a
/// code span (`` `cargo test` ``, its own backticks escaped), which the
/// tool row and the permission card show as the command itself.
fn tool_title(title: &str) -> String {
    match title.strip_prefix('`').and_then(|rest| rest.strip_suffix('`')) {
        Some(command) if !command.is_empty() => visible(&command.replace("\\`", "`")),
        _ => visible(title),
    }
}

/// A tool's content with nothing a terminal would act on; Windows line
/// ends read as line ends.
fn shown_content(content: ToolContent) -> ToolContent {
    let clean = |text: &str| visible(&text.replace("\r\n", "\n"));
    match content {
        ToolContent::Diff { path, old, new, cut } => ToolContent::Diff { path: visible(&path), old: old.as_deref().map(clean), new: clean(&new), cut },
        ToolContent::Text { text, more } => ToolContent::Text { text: clean(&text), more },
    }
}

#[derive(Clone, Debug, Default)]
pub struct Chats {
    pub chats: Vec<Chat>,
    /// The slots as chosen and the recipes that provide one, as agentd
    /// last said (spec 5); the side chat's agent settings show them.
    pub slots: Option<(crate::wire::Slots, Vec<crate::wire::Provider>)>,
    /// Recipes this desktop could launch that would provide a slot (the
    /// guest's catalog; their `url` is empty): the settings offer Launch.
    pub offered: Vec<crate::wire::Provider>,
    /// What the settings say about local models on this machine (the
    /// cloud: no GPU).
    pub machine_note: Option<String>,
    /// The jobs in `~/notes`, as agentd last listed them.
    pub jobs: Vec<Job>,
    /// Runs of jobs, newest first.
    pub runs: Vec<Run>,
    /// Jobs waiting for your approval, oldest first.
    pub approvals: Vec<Approval>,
    /// Requests from other machines (ZPKM v2 spec 7.3), newest first.
    pub requests: Vec<crate::wire::Request>,
}

impl Chats {
    pub fn by_window(&self, window: &str) -> Option<&Chat> {
        self.chats.iter().find(|chat| chat.window.as_deref() == Some(window))
    }

    pub fn get(&self, id: &str) -> Option<&Chat> {
        self.chats.iter().find(|chat| chat.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Chat> {
        self.chats.iter_mut().find(|chat| chat.id == id)
    }

    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|job| job.id == id)
    }

    pub fn run(&self, id: &str) -> Option<&Run> {
        self.runs.iter().find(|run| run.id == id)
    }

    /// The transcript of run `id`: its job's session.
    pub fn run_chat(&self, id: &str) -> Option<&Chat> {
        self.get(&self.run(id)?.session)
    }

    /// You approved or rejected `job` at `hash`: its card goes.
    pub fn decided(&mut self, job: &str, hash: &str) {
        self.approvals.retain(|approval| !(approval.job == job && approval.hash == hash));
    }

    /// Takes one message from agentd.
    pub fn apply(&mut self, message: FromAgentd) {
        match message {
            FromAgentd::Session { id, window, title, harness, state } => {
                if state == State::Closed {
                    self.chats.retain(|chat| chat.id != id);
                    return;
                }
                match self.get_mut(&id) {
                    Some(chat) => {
                        chat.state = state;
                        // A switch moves the session to another harness.
                        chat.harness = harness;
                        if !chat.running() {
                            chat.asked.clear();
                        }
                    }
                    None => self.chats.push(Chat { id, window, title: visible(&title), harness, state, entries: Vec::new(), asked: Vec::new(), usage: None, media: Default::default() }),
                }
            }
            FromAgentd::Update { session, item } => {
                if let Some(chat) = self.get_mut(&session) {
                    chat.push(item);
                }
            }
            FromAgentd::Permission { request, session, tool, options, risk, expires } => self.ask(&session, Asked { request, revision: 0, tool, options, risk, expires }),
            FromAgentd::PermissionChanged { request, revision, session, tool, options, risk, expires } => self.ask(&session, Asked { request, revision, tool, options, risk, expires }),
            FromAgentd::Jobs { jobs } => {
                self.jobs = jobs.into_iter().map(|job| Job { title: visible(&job.title), file: visible(&job.file), schedule: visible(&job.schedule), tools: job.tools.iter().map(|tool| visible(tool)).collect(), ..job }).collect();
                // A card for a hash that is approved now, or no longer the
                // job's, goes.
                let jobs = &self.jobs;
                self.approvals.retain(|approval| jobs.iter().any(|job| job.id == approval.job && job.hash == approval.hash && !job.approved));
            }
            FromAgentd::Run { run } => {
                let run = Run { summary: visible(&run.summary), ..run };
                match self.runs.iter_mut().find(|known| known.id == run.id) {
                    Some(known) => *known = run,
                    None => {
                        let at = self.runs.iter().position(|known| known.started <= run.started).unwrap_or(self.runs.len());
                        self.runs.insert(at, run);
                        self.runs.truncate(MAX_RUNS);
                    }
                }
            }
            FromAgentd::Approval { job, hash, title, text, tools, change } => {
                let approval = Approval { job, hash, title: visible(&title), text: visible(&text), tools: tools.iter().map(|tool| visible(tool)).collect(), change: change.map(|change| visible(&change)) };
                match self.approvals.iter_mut().find(|known| known.job == approval.job) {
                    Some(known) => *known = approval,
                    None => self.approvals.push(approval),
                }
            }
            // Tool calls are the desktop's to answer (`mux::agent::cards`).
            FromAgentd::Tool { .. } => {}
            // Sign-in states are the desktop's (`Agent::auth`).
            FromAgentd::Auth { .. } => {}
            // The next due time is the cloud desktop's, for the keeper's
            // wake (`ui::agent` in zydra-guest); the local one is awake.
            FromAgentd::NextDue { .. } => {}
            FromAgentd::Request { request } => {
                let request = crate::wire::Request { from: visible(&request.from), text: visible(&request.text), summary: visible(&request.summary), ..request };
                match self.requests.iter_mut().find(|known| known.id == request.id) {
                    Some(known) => *known = request,
                    None => {
                        let at = self.requests.iter().position(|known| known.received <= request.received).unwrap_or(self.requests.len());
                        self.requests.insert(at, request);
                        self.requests.truncate(MAX_REQUESTS);
                    }
                }
            }
            FromAgentd::Slots { slots, providers } => self.slots = Some((slots, providers)),
            FromAgentd::PermissionGone { request } => {
                for chat in &mut self.chats {
                    chat.asked.retain(|asked| asked.request != request);
                }
            }
            FromAgentd::Error { session, text } => {
                if let Some(chat) = session.as_deref().and_then(|session| self.get_mut(session)) {
                    chat.entries.push(Entry::Error { text: visible(&text) });
                }
            }
            FromAgentd::Media { session, src, media } => {
                if let Some(chat) = self.get_mut(&session) {
                    // By `src` as the chat has it: its text is made visible too.
                    chat.media.insert(visible(&src), crate::wire::Media { note: visible(&media.note), ..media });
                }
            }
        }
    }

    /// agentd asks `asked` in `session`'s chat, or the open request with its
    /// number says that now.
    fn ask(&mut self, session: &str, asked: Asked) {
        let Some(chat) = self.get_mut(session) else { return };
        // A job's request is unattended whatever agentd says: no "always"
        // answer can be given to it here, and one that came without a level
        // counts as the highest.
        let job = chat.window.as_deref().is_some_and(|window| crate::wire::job_of_window(window).is_some());
        let risk = if job { Some(asked.risk.unwrap_or(4)) } else { asked.risk };
        let tool = chat.completed(shown(asked.tool));
        let options = answers(&tool, asked.options)
            .into_iter()
            .filter(|choice| risk.is_none() || !choice.kind.starts_with("allow_always"))
            .map(|choice| Choice { name: visible(&choice.name), ..choice })
            .collect();
        let asked = Asked { tool, options, risk: risk.map(|risk| risk.min(4)), ..asked };
        match chat.asked.iter_mut().find(|open| open.request == asked.request) {
            Some(open) => *open = asked,
            None => chat.asked.push(asked),
        }
    }

    /// Shows card `request` (a tool call's, `cards::Card::as_request`) in
    /// `session`'s chat, or updates it there (a folded ask).
    pub fn card(&mut self, session: &str, request: u64, tool: Tool, options: Vec<Choice>) {
        let Some(chat) = self.get_mut(session) else { return };
        let tool = shown(tool);
        let options = answers(&tool, options);
        match chat.asked.iter_mut().find(|asked| asked.request == request) {
            Some(asked) => (asked.tool, asked.options) = (tool, options),
            None => chat.asked.push(Asked { request, revision: 0, tool, options, risk: None, expires: None }),
        }
    }

    /// A download button in `session`'s transcript.
    pub fn download(&mut self, session: &str, id: u64, name: &str, size: u64) {
        if let Some(chat) = self.get_mut(session) {
            chat.entries.push(Entry::Download { id, name: visible(name), size });
        }
    }

    /// Drops a permission request the desktop answered.
    /// A desktop sends only an answer its card offered: `option` is one
    /// of request `request`'s options as shown (a job's never include
    /// "always").
    pub fn answerable(&self, request: u64, option: &str) -> bool {
        self.chats.iter().flat_map(|chat| &chat.asked).any(|asked| asked.request == request && asked.options.iter().any(|choice| choice.id == option))
    }

    pub fn answered(&mut self, request: u64) {
        for chat in &mut self.chats {
            chat.asked.retain(|asked| asked.request != request);
        }
    }
}

/// Columns of a title a question shows; the request's card has the rest.
const QUESTION: usize = 60;

/// A call's title as its request's question holds it: on one line, its line
/// ends marked, and no longer than a few rows.
pub(crate) fn in_question(title: &str) -> String {
    let mut line = title.replace('\n', " \u{21B5} ");
    if let Some((at, _)) = line.char_indices().nth(QUESTION) {
        line.truncate(at);
        line.push('\u{2026}');
    }
    line
}

/// The question a permission request asks: a tool card's title as it
/// is (it names who, what and the task), the agent's own requests as
/// "Allow TITLE (KIND)?".
pub fn question(asked: &Asked) -> String {
    let title = in_question(&asked.tool.title);
    if asked.tool.kind == "zydra" { title } else { format!("Allow {title} ({})?", asked.tool.kind) }
}

/// A tool call's status as one character.
pub fn status_mark(status: ToolStatus) -> &'static str {
    match status {
        ToolStatus::Pending => "\u{25CB}",
        ToolStatus::InProgress => "\u{25D4}",
        ToolStatus::Completed => "\u{2713}",
        ToolStatus::Failed => "\u{2717}",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_join_into_entries_and_tool_updates_change_their_call() {
        let mut chats = Chats::default();
        chats.apply(FromAgentd::Session { id: "s".into(), window: Some("w1".into()), title: "shell".into(), harness: "claude".into(), state: State::Running });
        let update = |item| FromAgentd::Update { session: "s".into(), item };
        chats.apply(update(Item::User { text: "why".into(), attached: vec![] }));
        chats.apply(update(Item::Text { text: "Be".into() }));
        chats.apply(update(Item::Text { text: "cause\u{1B}[2J".into() }));
        chats.apply(update(Item::Tool { tool: Tool { id: "t".into(), title: "Read".into(), ..Tool::default() } }));
        chats.apply(update(Item::ToolUpdate { id: "t".into(), status: Some(ToolStatus::Completed), title: Some("Read src/lib.rs".into()), content: None }));
        chats.apply(update(Item::Text { text: "done".into() }));
        let chat = chats.by_window("w1").unwrap();
        assert_eq!(
            chat.last_turn(),
            [
                Entry::Agent { text: "Because\u{241B}[2J".into() },
                Entry::Tool { tool: Tool { id: "t".into(), title: "Read src/lib.rs".into(), status: ToolStatus::Completed, ..Tool::default() } },
                Entry::Agent { text: "done".into() },
            ]
        );
    }

    /// A job's permission request (unattended) never offers "always" on
    /// the desktop, even when agentd sent one or no risk level, and the
    /// desktop sends only an answer its card offered; a window session's
    /// request keeps its options.
    #[test]
    fn a_jobs_request_offers_no_always_and_only_offered_answers_go() {
        let mut chats = Chats::default();
        chats.apply(FromAgentd::Session { id: "job".into(), window: Some(crate::wire::job_window("mail")), title: "Mail digest".into(), harness: "claude".into(), state: State::Running });
        chats.apply(FromAgentd::Session { id: "win".into(), window: Some("w1".into()), title: "shell".into(), harness: "claude".into(), state: State::Running });
        let options = || {
            vec![
                Choice { id: "once".into(), name: "Allow".into(), kind: "allow_once".into() },
                Choice { id: "always".into(), name: "Always allow".into(), kind: "allow_always".into() },
                Choice { id: "no".into(), name: "Reject".into(), kind: "reject_once".into() },
                Choice { id: "never".into(), name: "Always reject".into(), kind: "reject_always".into() },
            ]
        };
        let tool = Tool { id: "t".into(), title: "Read a note".into(), kind: "execute".into(), ..Tool::default() };
        chats.apply(FromAgentd::Permission { request: 1, session: "job".into(), tool: tool.clone(), options: options(), risk: Some(3), expires: None });
        chats.apply(FromAgentd::Permission { request: 2, session: "job".into(), tool: tool.clone(), options: options(), risk: None, expires: None });
        chats.apply(FromAgentd::Permission { request: 3, session: "win".into(), tool, options: options(), risk: None, expires: None });
        let ids = |session: &str, request: u64| chats.get(session).unwrap().asked.iter().find(|asked| asked.request == request).map(|asked| (asked.options.iter().map(|choice| choice.id.clone()).collect::<Vec<_>>(), asked.risk)).unwrap();
        assert_eq!(ids("job", 1), (vec!["once".to_owned(), "no".into(), "never".into()], Some(3)));
        assert_eq!(ids("job", 2), (vec!["once".to_owned(), "no".into(), "never".into()], Some(4)), "no level: the highest");
        assert_eq!(ids("win", 3).0, ["once", "always", "no", "never"]);
        assert!(!chats.answerable(1, "always") && !chats.answerable(2, "always"));
        assert!(chats.answerable(1, "once") && chats.answerable(3, "always"));
        assert!(!chats.answerable(9, "once"), "no such request");
    }

    /// A request with some of its input missing can only be refused, an
    /// answer kept from before included; one that grows past the cap too.
    #[test]
    fn a_cut_request_can_only_be_refused() {
        let mut chats = Chats::default();
        chats.apply(FromAgentd::Session { id: "s".into(), window: None, title: "shell".into(), harness: "claude".into(), state: State::Running });
        let choice = |id: &str, kind: &str| Choice { id: id.into(), name: id.into(), kind: kind.into() };
        let options = || vec![choice("once", "allow_once"), choice("always", "allow_always"), choice("new", "allow_new_kind"), choice("no", "reject_once")];
        let whole = Tool { kind: "execute".into(), detail: r#"{"command":"ls"}"#.into(), title_cut: Some(0), detail_cut: Some(0), ..Tool::default() };
        let diff = |cut| crate::wire::ToolContent::Diff { path: "/a".into(), old: None, new: String::new(), cut };
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(4000));
        for (request, tool, offered) in [
            (1, whole.clone(), 4),
            (2, Tool { detail_cut: Some(9), ..whole.clone() }, 1),
            (3, Tool { detail_cut: None, ..whole.clone() }, 4),
            (4, Tool { detail_cut: None, detail: long.clone(), ..whole.clone() }, 1),
            (5, Tool { detail: long, ..whole.clone() }, 4),
            (6, Tool { content: vec![diff(true)], ..whole.clone() }, 1),
            (7, Tool { content: vec![diff(false)], ..whole.clone() }, 4),
            (8, Tool { kind: "edit".into(), detail: r#"{"file_path":"/a","content":"b"}"#.into(), content: vec![diff(true)], ..whole.clone() }, 4),
        ] {
            chats.apply(FromAgentd::Permission { request, session: "s".into(), tool, options: options(), risk: None, expires: None });
            assert_eq!(chats.get("s").unwrap().asked.last().unwrap().options.len(), offered, "request {request}");
            assert!(chats.answerable(request, "no") && chats.answerable(request, "once") == (offered == 4));
        }
        // A card that grows.
        chats.card("s", 9, whole.clone(), options());
        assert!(chats.answerable(9, "once"));
        chats.card("s", 9, Tool { detail_cut: Some(1), ..whole }, options());
        assert!(!chats.answerable(9, "once") && chats.answerable(9, "no"));
    }

    /// Claude Code's shell command titles come as a code span; the card
    /// asks about the command itself, its own backticks kept.
    #[test]
    fn a_commands_code_span_title_shows_as_the_command() {
        let mut chats = Chats::default();
        chats.apply(FromAgentd::Session { id: "s".into(), window: Some("w1".into()), title: "shell".into(), harness: "claude".into(), state: State::Running });
        let tool = Tool { id: "t".into(), title: "`echo \\`date\\``".into(), kind: "execute".into(), ..Tool::default() };
        chats.apply(FromAgentd::Permission { request: 1, session: "s".into(), tool, options: Vec::new(), risk: None, expires: None });
        let asked = &chats.get("s").unwrap().asked[0];
        assert_eq!(question(asked), "Allow echo `date` (execute)?");
        chats.apply(FromAgentd::Update { session: "s".into(), item: Item::Tool { tool: Tool { id: "u".into(), title: "`ls`".into(), ..Tool::default() } } });
        chats.apply(FromAgentd::Update { session: "s".into(), item: Item::ToolUpdate { id: "u".into(), status: None, title: Some("`ls -la`".into()), content: None } });
        assert!(matches!(chats.get("s").unwrap().last_turn().last(), Some(Entry::Tool { tool }) if tool.title == "ls -la"));
        assert_eq!(tool_title("`"), "`", "a lone backtick stays");
    }
}
