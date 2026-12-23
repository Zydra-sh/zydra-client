// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra-agentd/1`: what the desktop and `zydra agentd` say to each other,
//! one JSON object per line on agentd's stdin and stdout. Only the desktop
//! that started agentd holds these pipes; no agent ever sees them.
//!
//! Everything agentd sends is already checked: agent text is capped, and
//! the desktop still draws every string through
//! [`crate::text::visible`] before it reaches a cell.

use serde::{Deserialize, Serialize};

/// The desktop to agentd.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToAgentd {
    /// A message from the prompt box or the side chat. `window` names the
    /// window session (`None`: the General session). A window with no
    /// session yet gets one, in `cwd` (home when `None`).
    Ask {
        window: Option<String>,
        title: String,
        cwd: Option<String>,
        #[serde(default)]
        context: Vec<Context>,
        text: String,
        /// The harness a new session uses (claude, codex); agentd's
        /// default when `None`.
        #[serde(default)]
        harness: Option<String>,
    },
    /// Start `harness`'s adapter now (the side chat opened), so its sign-in
    /// state is known before the first message.
    Warm { harness: String },
    /// Stop the session's running turn (`session/cancel`).
    Cancel { session: String },
    /// The answer to a [`FromAgentd::Permission`]: the chosen option's id,
    /// or `None` for "cancelled". `revision`: of the card it was given to
    /// ([`FromAgentd::PermissionChanged`]).
    PermissionAnswer {
        request: u64,
        option: Option<String>,
        #[serde(default)]
        revision: u32,
    },
    /// End a session: its tab closed.
    Close { session: String },
    /// The answer to a [`FromAgentd::Tool`] call: MCP content blocks, and
    /// whether it failed (or was denied).
    ToolResult { call: u64, content: serde_json::Value, error: bool },
    /// The slots' choices (spec 5): which providing recipe each slot uses.
    /// agentd keeps them for this desktop and gives new sessions their MCP
    /// servers.
    SetSlots { slots: Slots },
    /// The session's next message goes to `harness` (claude, codex, or
    /// `model`: the Model slot's runner) in a new agent session that starts
    /// with a summary of this one (spec 5.2: the tab's chip).
    Switch { session: String, harness: String },
    /// Keep the session's last turn in the Memory slot (spec 5.1: a turn
    /// you mark useful).
    Remember { session: String },
    /// The job hashes the desktop approved, the whole set (ZPKM v2 spec 7):
    /// sent after every `Warm` and on each change. agentd runs a job only
    /// while its current hash is in the latest set, and keeps the set only
    /// in memory.
    Approvals { hashes: Vec<String> },
    /// Run job `job` now (the Feed tab's Run now), if it is approved.
    RunNow { job: String },
    /// A reply typed in the Feed tab: the next prompt of run `run`'s job
    /// session.
    Reply { run: String, text: String },
    /// A request from another machine (ZPKM v2 spec 7.3), as
    /// `zydra agentd request --from MACHINE` hands it to agentd over its
    /// socket, where the answer goes back. `from` is the name the forced
    /// command in `authorized_keys` gives, never one the other machine
    /// picks. The desktop never sends it: agentd ignores it on stdin.
    Request { from: String, text: String },
    /// Fetch the remote picture or video `src` of session `session`'s
    /// answer: the user clicked its "Load" row. agentd fetches nothing
    /// remote before this. For one whose decoded copy was dropped: decode
    /// it again.
    LoadMedia { session: String, src: String },
}

/// What the desktop attaches to a window session's prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Context {
    /// A terminal window's text (`zydra://window/<id>/text`).
    Text { uri: String, text: String },
    /// A GUI window's picture: PNG, base64, at most 1568 px on its long
    /// side. Sent only to an agent that takes images.
    Image { uri: String, data: String },
}

impl Context {
    /// What the transcript calls it.
    pub fn label(&self) -> String {
        match self {
            Self::Text { text, .. } => format!("window text, {} lines", text.lines().count()),
            Self::Image { .. } => "window picture".to_owned(),
        }
    }
}

/// A session's state, as its tab and the prompt box show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Waiting for the adapter to start or the session to open.
    Starting,
    /// No turn running.
    #[default]
    Idle,
    /// A turn is running.
    Running,
    /// Its adapter can't run (not installed, crashed too often).
    Failed,
    /// Closed: the last message about it.
    Closed,
}

/// agentd to the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromAgentd {
    /// A session appeared or changed state.
    Session { id: String, window: Option<String>, title: String, harness: String, state: State },
    /// One item of a session's transcript.
    Update { session: String, item: Item },
    /// The agent asks before a tool call (ACP `session/request_permission`).
    /// `risk`: a job session's request rated 0 to 4 from what the call
    /// does (ZPKM v2 spec 7.1), `None` for window sessions.
    Permission {
        request: u64,
        session: String,
        tool: Tool,
        options: Vec<Choice>,
        #[serde(default)]
        risk: Option<u8>,
        /// A job session's request: when agentd refuses it unanswered
        /// (`:WAIT:` after it asked), unix seconds. For showing on a phone
        /// (ZPKM v2 spec 7.1); agentd keeps the deadline itself.
        #[serde(default)]
        expires: Option<i64>,
    },
    /// The call of an open [`FromAgentd::Permission`] says something else
    /// now, for the `revision`th time: its card takes the new text and has to
    /// be read again. It opens anew where the last text was answered already:
    /// agentd takes no answer that allows an older one.
    PermissionChanged {
        request: u64,
        revision: u32,
        session: String,
        tool: Tool,
        options: Vec<Choice>,
        #[serde(default)]
        risk: Option<u8>,
        #[serde(default)]
        expires: Option<i64>,
    },
    /// A permission request is over without the desktop's answer (the turn
    /// was cancelled or ended).
    PermissionGone { request: u64 },
    /// A session's agent called a zydra MCP tool during turn `turn`, whose
    /// message began with `task`. The desktop asks where its rules say so
    /// and answers with [`ToAgentd::ToolResult`].
    Tool { call: u64, session: String, turn: u64, task: String, tool: String, args: serde_json::Value },
    /// A harness's sign-in state on this machine: `authenticated`,
    /// `unauthenticated`, `missing` (no adapter; `label` says how to
    /// install it) or the adapter's own word; `label` as the adapter puts
    /// it ("Not logged in").
    Auth { harness: String, state: String, label: String },
    /// Something went wrong; `session` when it's one session's.
    Error { session: Option<String>, text: String },
    /// The slots as chosen, and the recipes running now that provide one
    /// (on `Warm` and after `SetSlots`).
    Slots { slots: Slots, providers: Vec<Provider> },
    /// The jobs in `~/notes`, the whole list (on `Warm` and on change).
    Jobs { jobs: Vec<Job> },
    /// One run's newest state.
    Run { run: Run },
    /// Job `job` at `hash` waits for your approval: `text` is the heading
    /// as approved would read, `change` a plain diff against the text you
    /// last approved, when there was one. The desktop draws its own card
    /// from these fields and keeps what you approve.
    Approval { job: String, hash: String, title: String, text: String, tools: Vec<String>, change: Option<String> },
    /// When the earliest approved job runs next, unix seconds (`None`: no
    /// approved job has another run), after each read of the jobs. The
    /// cloud desktop reports it to the keeper, which wakes a parked VM for
    /// it (ZPKM v2 spec 7.2).
    NextDue { at: Option<i64> },
    /// A request from another machine, as the Feed tab lists it: on
    /// `Warm` and each time it changes.
    Request { request: Request },
    /// What a picture or video an answer of `session` references came to
    /// (`![caption](src)`, [`crate::rich`]), keyed by `src` as written.
    Media { session: String, src: String, media: Media },
}

/// A request from another machine (ZPKM v2 spec 7.3). It runs only as a
/// run of the first job in file order whose `:REQUESTS:` names `from`,
/// and only while that job is approved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    /// The machine's name from the forced command (`--from`).
    pub from: String,
    /// What it asks, at most 16 KiB.
    pub text: String,
    /// Unix seconds.
    pub received: i64,
    /// The job it runs under, when one accepts it.
    pub job: Option<String>,
    /// Its run, once started.
    pub run: Option<String>,
    /// `queued` (waiting for a free run), `running`, then the run's end
    /// (`done`, `failed`, `rejected`, `limit`), or `refused` (no approved
    /// job takes requests from `from`).
    pub state: String,
    /// Why it was refused, or the first line of the answer.
    pub summary: String,
}

/// A job: an org heading tagged `:agent:` in `~/notes` (ZPKM v2 spec 7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// Its `:ID:`, else `FILE::HEADING`.
    pub id: String,
    pub title: String,
    /// The org file it is in, by name.
    pub file: String,
    /// Its timestamp as org writes it (`<2026-12-22 Tue 08:00 +1d>`).
    pub schedule: String,
    /// When it runs next, unix seconds.
    pub next: Option<i64>,
    /// Its current hash is in the desktop's approved set.
    pub approved: bool,
    /// SHA-256 (hex) of what it says (`jobs::hash` in agentd).
    pub hash: String,
    /// The slot tools it may use (`:TOOLS:`).
    pub tools: Vec<String>,
}

/// One run of a job: a turn of the job's session with no window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    /// The job's id.
    pub job: String,
    /// The job's session (`FromAgentd::Session`).
    pub session: String,
    /// Unix seconds.
    pub started: i64,
    /// `running`, `done`, `failed`, `waiting` (for a permission answer),
    /// `rejected` (a request waited out or was withdrawn) or `limit` (it
    /// ran past `:LIMIT:`).
    pub state: String,
    /// Its feed note's file name in `~/notes`, once written.
    pub note: Option<String>,
    /// The first line of its answer, or why it ended.
    pub summary: String,
}

/// The window id agentd gives job `job`'s session: never a window's,
/// never `None` (that is General).
pub fn job_window(job: &str) -> String {
    format!("{JOB_WINDOW}{job}")
}

/// The job of a session's window id, if it is a job's session.
pub fn job_of_window(window: &str) -> Option<&str> {
    window.strip_prefix(JOB_WINDOW)
}

const JOB_WINDOW: &str = "job:";

/// One entry of a transcript. Text and thoughts arrive in chunks the
/// desktop appends to the entry before when it is of the same kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum Item {
    /// Your message, and what went with it.
    User {
        text: String,
        #[serde(default)]
        attached: Vec<String>,
    },
    /// A chunk of the agent's answer (Markdown).
    Text { text: String },
    /// A chunk of the agent's thinking.
    Thought { text: String },
    /// A tool call started.
    Tool { tool: Tool },
    /// A tool call changed. `content`, when sent, replaces what it showed.
    ToolUpdate {
        id: String,
        status: Option<ToolStatus>,
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<Vec<ToolContent>>,
    },
    /// The agent's plan, whole.
    Plan { entries: Vec<PlanEntry> },
    /// The turn ended: `end_turn`, `cancelled`, `max_tokens`, `refusal`,
    /// `error`.
    TurnEnd { stop: String },
    /// The session's context: `used` tokens of a window of `size`, and
    /// what the session cost so far as a short label (`$0.05`), as ACP's
    /// `usage_update` says. The chat shows the latest; it is no entry.
    Usage {
        used: u64,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost: Option<String>,
    },
    /// A line from agentd itself ("context sent as text").
    Note { text: String },
}

/// A tool call as the transcript and a permission request show it: never
/// from the title alone, so `detail` carries the raw command or paths.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tool {
    pub id: String,
    pub title: String,
    /// ACP's kind: read, edit, delete, move, search, execute, think, fetch,
    /// other.
    pub kind: String,
    pub status: ToolStatus,
    /// The raw input, as compact JSON. agentd shortens a long one from the
    /// inside, so it still parses (`zydra_agentd::acp`); each shortened part
    /// says how much is missing ([`crate::text::cut`]).
    #[serde(default)]
    pub detail: String,
    /// Bytes agentd left out of `title` and of `detail`: `Some(0)` when they
    /// are whole, `None` when nobody counted (an older agentd or transcript):
    /// they may be cut, unsaid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_cut: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_cut: Option<u64>,
    /// What the call came to, as ACP's tool call `content` says it: the
    /// files it changed and its output, capped by agentd.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<ToolContent>,
}

/// A diff's text before and after, at most, each; past it agentd sends
/// the path only (`cut`).
pub const MAX_DIFF_BYTES: usize = 64 * 1024;
/// An output's last lines kept, at most, and its bytes.
pub const MAX_OUTPUT_LINES: usize = 200;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// One part of what a tool call came to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolContent {
    /// A file edit: `old` is `None` for a new file. With `cut` the texts
    /// were over [`MAX_DIFF_BYTES`] and are empty.
    Diff {
        path: String,
        old: Option<String>,
        new: String,
        #[serde(default)]
        cut: bool,
    },
    /// Text or a terminal's output: its last [`MAX_OUTPUT_LINES`] lines
    /// (and [`MAX_OUTPUT_BYTES`]), with `more` lines before them left out.
    Text {
        text: String,
        #[serde(default)]
        more: u32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
}

/// A permission option: ACP's `allow_once`, `allow_always`, `reject_once`,
/// `reject_always`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub text: String,
    /// pending, in_progress, completed.
    pub status: String,
}

/// One line of the wire.
pub fn line<T: Serialize>(message: &T) -> String {
    let mut text = serde_json::to_string(message).unwrap_or_default();
    text.push('\n');
    text
}

/// A picture or a video as agentd resolved it for the chat.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Media {
    pub state: MediaState,
    pub kind: MediaKind,
    /// Ready: agentd's decoded copy, raw RGBA frames back to back,
    /// `width * height * 4` bytes each.
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub frames: u32,
    /// A video's time per frame.
    #[serde(default)]
    pub gap_ms: u32,
    /// Remote: the host a click would fetch from, empty for a local one whose
    /// decoded copy was dropped (a click decodes it again). Refused or
    /// failed: why, in a few words.
    #[serde(default)]
    pub note: String,
}

impl Media {
    /// The bytes [`Media::file`] must hold.
    pub fn bytes(&self) -> Option<u64> {
        u64::from(self.width).checked_mul(u64::from(self.height))?.checked_mul(4)?.checked_mul(u64::from(self.frames))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaState {
    /// Being decoded or fetched.
    #[default]
    Loading,
    Ready,
    /// Fetched, or decoded again, only after a click.
    Remote,
    /// Not shown: outside the allowed folders, too large, not a picture.
    Refused,
    /// The decoder or the fetch failed.
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    #[default]
    Image,
    Video,
}

/// What each slot uses (ZPKM v2 spec 5): a providing recipe's id, or none.
/// The Model slot names a recipe serving an OpenAI-style API: new
/// sessions then run OpenCode (or Hermes, `runner`) on it instead of the
/// plan's harness.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slots {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// What runs the Model slot's model: `opencode` (when `None`) or
    /// `hermes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
}

/// A running recipe that provides a slot, as the desktop's recipe runner
/// lists it (`providers.json`): its id and name, the slot, and where it
/// answers on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub recipe: String,
    pub name: String,
    /// `model`, `memory`, `knowledge` or `tools`.
    pub slot: String,
    /// `http://127.0.0.1:PORT/PATH`.
    pub url: String,
    /// `mcp-http` or `openai`.
    pub protocol: String,
}
