// SPDX-License-Identifier: AGPL-3.0-only
//! agentd's state: the adapters (one process per harness, serving every
//! session of that harness), the sessions and their turns, permission
//! requests in flight. One thread owns it; the desktop's reader, each
//! adapter's reader and a timer feed it [`Event`]s.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufReader, Read, Write};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::acp::{self, AgentCaps, Incoming};
use super::jobs::Job;
use super::lines::Lines;
use super::scheduler::Scheduler;
use super::store::{Entry, Store};
use zydra_agent_ui::wire::{self, Context, FromAgentd, Item, Run, State, ToAgentd, ToolStatus};

/// Live turns per desktop at most; more wait their turn.
pub const MAX_RUNNING: usize = 3;
/// Sessions the index keeps at most; the least recently used go.
pub const MAX_SESSIONS: usize = 20;
/// An adapter with no turn running stops after this.
pub const IDLE_STOP: Duration = Duration::from_secs(10 * 60);
/// The recipe supervisor's rule: this many crashes inside [`CRASH_WINDOW`]
/// and the adapter is not started again until the oldest leaves it.
pub const MAX_CRASHES: usize = 5;
pub const CRASH_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Transcript items a fresh session gets as a summary, at most.
const SUMMARY_ITEMS: usize = 40;
/// The harnesses that run the Model slot's model.
const MODEL_RUNNERS: [&str; 2] = ["opencode", "hermes"];
/// An agent that doesn't answer a switch to asking within this is taken to
/// have refused it. Before its first message, which waits, an adapter may
/// still be starting: that costs nothing.
const SWITCH_WAIT: Duration = Duration::from_secs(30);
/// The same in a turn, where it acts unasked meanwhile.
const LEFT_WAIT: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(5) };
/// An agent whose turn Zydra stopped because it doesn't ask gets this long
/// to end it; then its adapter is stopped.
const STOP_WAIT: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(3) };

pub enum Event {
    Desktop(ToAgentd),
    /// The desktop's pipe closed: agentd ends.
    DesktopGone,
    /// A line from adapter `harness`'s stdout, of process `generation`.
    Line(String, u64, String),
    /// Adapter process `generation` of `harness` ended: how.
    Exited(String, u64, String),
    /// The timer: idle adapters stop.
    Tick,
    /// An MCP helper (`zydra agentd mcp`) connected: its connection number
    /// and a writer.
    McpConnected(u64, std::os::unix::net::UnixStream),
    /// A line from MCP helper connection `n`.
    McpCall(u64, Value),
    /// A retain into the Memory slot for session `id` ended: the note to
    /// show (`memory`).
    Kept(String, String),
    /// The jobs were read at unix time `now` (`None`: the export isn't
    /// installed).
    Exported(i64, Option<Result<Vec<Job>, String>>),
    /// Run `run`'s feed note was written: its file name, or why not.
    Fed(String, Result<String, String>),
    /// An `ask_machine` call on MCP connection `n` (its call id) ended:
    /// the other machine's answer and its note, or why not.
    Asked(u64, Value, Result<super::requests::Answer, String>),
    /// A picture or video of session `session`'s answer, `src` as
    /// written, was resolved (`media`).
    Media(String, String, wire::Media),
    /// [`LEFT_WAIT`] is over for `session`'s switch to asking `request`.
    LeftWaited { session: String, request: u64 },
    /// [`STOP_WAIT`] is over for turn `turn` of `session`, in process
    /// `generation` of `harness`.
    StopWaited { harness: String, generation: u64, session: String, turn: u64 },
}

/// A started adapter process.
pub struct Spawned {
    pub stdin: Box<dyn Write + Send>,
    pub stdout: Box<dyn Read + Send>,
    /// Asks the process and what it started to end (idle stop, agentd's
    /// end).
    pub stop: Box<dyn FnMut() + Send>,
    /// Ends them for certain, a little later: for an agent that went on
    /// without asking.
    pub kill: Box<dyn FnMut() + Send>,
    /// Waits for the process after its stdout ended: how it ended.
    pub wait: Box<dyn FnOnce() -> String + Send>,
}

/// Starts adapters: real processes in agentd, threads in tests.
pub trait Spawner: Send {
    /// The harness's adapter with `env` added to its environment, or why
    /// it can't start ("not installed ...").
    fn spawn(&mut self, harness: &str, env: &[(String, String)]) -> Result<Spawned, String>;
    /// How to install `harness`'s adapter.
    fn install(&self, harness: &str) -> &'static str {
        super::adapter(harness).map_or("", |adapter| adapter.install)
    }
    /// Whether agentd knows `harness`.
    fn known(&self, harness: &str) -> bool {
        matches!(harness, "claude" | "codex" | "opencode" | "hermes")
    }
    /// "Claude Code" for "claude".
    fn label(&self, harness: &str) -> String {
        match harness {
            "claude" => "Claude Code".into(),
            "codex" => "Codex".into(),
            "opencode" => "OpenCode".into(),
            "hermes" => "Hermes".into(),
            other => other.into(),
        }
    }
}

enum Pending {
    Initialize,
    /// `session/new` for this session; `summary` when it replaces one the
    /// agent couldn't load.
    New(String),
    /// `session/resume` (`true`) or `session/load` (`false`).
    Load(String, bool),
    /// `session/set_mode` to the session's asking mode ([`Switching`]).
    Mode(String),
    Prompt(String),
}

struct Adapter {
    generation: u64,
    /// This process's end isn't dealt with yet ([`Host::ended`]).
    live: bool,
    stdin: Option<Box<dyn Write + Send>>,
    stop: Option<Box<dyn FnMut() + Send>>,
    kill: Option<Box<dyn FnMut() + Send>>,
    ready: bool,
    caps: AgentCaps,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    crashes: VecDeque<Instant>,
    /// Stopped on purpose: its end is no crash.
    stopping: bool,
    /// Stopped because this session's turn went on unasked
    /// ([`Event::StopWaited`]).
    stopped_for: Option<String>,
    last_active: Instant,
}

impl Adapter {
    fn new() -> Self {
        Self { generation: 0, live: false, stdin: None, stop: None, kill: None, ready: false, caps: AgentCaps::default(), next_id: 1, pending: HashMap::new(), crashes: VecDeque::new(), stopping: false, stopped_for: None, last_active: Instant::now() }
    }

    fn running(&self) -> bool {
        self.stdin.is_some()
    }

    fn send(&mut self, line: &str) {
        if let Some(stdin) = self.stdin.as_mut()
            && (stdin.write_all(line.as_bytes()).is_err() || stdin.flush().is_err())
        {
            // The reader sees the end and reports it.
            self.stdin = None;
        }
    }

    fn request(&mut self, method: &str, params: Value, pending: Pending) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, pending);
        let line = acp::request(id, method, params);
        self.send(&line);
        id
    }
}

struct Prompt {
    context: Vec<Context>,
    text: String,
    /// The run this prompt starts, if a job's.
    run: Option<String>,
}

struct Session {
    entry: Entry,
    state: State,
    /// The agent's session is open on the running adapter.
    open: bool,
    /// The `session/new`, `load` or `resume` on its way: its request's id.
    opening: Option<u64>,
    /// Loading replays the history as updates: they are not shown again.
    replaying: bool,
    /// The next prompt starts with a summary of the transcript (the agent
    /// lost the session).
    summarise: bool,
    /// The mode in which the agent asks before it acts (`acp::asking`);
    /// `None` for one that has no such modes.
    asking: Option<String>,
    /// A switch to it is on its way: no prompt goes out before it's there.
    switching: Option<Switching>,
    /// Text or thought chunks not written to the transcript yet: they are
    /// written joined, when something else arrives.
    unsaved: Option<Item>,
    queue: VecDeque<Prompt>,
    turn: Option<u64>,
    /// The running turn's first 60 characters of your text: cards name the
    /// task by it.
    task: String,
    /// Names this session to agentd's MCP socket (`mcp`); new each run.
    token: String,
    /// The run whose prompt the running turn is.
    run: Option<String>,
}

struct Switching {
    /// Its request's id: a late answer to an earlier one counts for nothing.
    request: u64,
    since: Instant,
    /// The mode the agent said it went to instead: Claude Code's adapter
    /// answers a switch it did not make like one it made.
    elsewhere: Option<String>,
}

impl Session {
    fn new(entry: Entry, state: State) -> Self {
        Self { entry, state, open: false, opening: None, replaying: false, summarise: false, asking: None, switching: None, unsaved: None, queue: VecDeque::new(), turn: None, task: String::new(), token: new_id(), run: None }
    }

    /// The job whose session this is.
    fn job(&self) -> Option<&str> {
        self.entry.window.as_deref().and_then(wire::job_of_window)
    }
}

struct Request {
    harness: String,
    generation: u64,
    id: Value,
    session: String,
    /// What the agent asked: its call as the last update has it, and the
    /// options. An answer that allows counts only for `revision` of it.
    params: Value,
    revision: u32,
    /// A job session's request: the options the desktop may choose (never
    /// an "always" one), the one that rejects, when it was asked and how
    /// long it waits before it is rejected.
    unattended: Option<Unattended>,
    /// An `ask_machine` call waiting for this card: agentd answers it, not
    /// an agent's ACP request.
    machine: Option<Machine>,
}

struct Unattended {
    allowed: Vec<String>,
    reject: Option<String>,
    asked: Instant,
    wait: Duration,
}

/// An `ask_machine` call: its MCP connection and call id, and what it
/// would send where.
struct Machine {
    connection: u64,
    id: Value,
    host: String,
    text: String,
}

/// A request from another machine and the socket connection waiting for
/// its answer (`None` once answered).
struct Received {
    request: wire::Request,
    connection: Option<u64>,
    received: Instant,
    /// Its job's `:LIMIT:`: it waits for a free run at most this long.
    limit: Duration,
}

/// Requests from other machines agentd lists, at most.
const MAX_REQUESTS: usize = 50;
/// Requests one machine may have waiting or running at once: a machine
/// whose key was stolen can't queue runs without end.
const MACHINE_OPEN: usize = 4;
/// The option ids of an `ask_machine` card.
const SEND: &str = "send";
const KEEP: &str = "keep";

/// A run in progress.
struct Live {
    job: String,
    session: String,
    title: String,
    tags: Vec<String>,
    harness: String,
    started: i64,
    /// Past this it is cancelled with state `limit`.
    deadline: Instant,
    /// Why agentd ends it, if it does: `limit` or `rejected`.
    ending: Option<&'static str>,
    /// When agentd cancelled it.
    cancelled: Option<Instant>,
    /// The agent's text, and the text since its last tool call.
    text: String,
    last: String,
    /// Its tool calls: id, status, title, kind.
    log: Vec<(String, ToolStatus, String, String)>,
    /// Why it ended before it began, for the Feed tab.
    why: Option<String>,
}

/// Runs at the same time, at most.
pub const MAX_RUNS: usize = 2;
/// A cancelled run whose agent doesn't end its turn within this is ended.
const CANCEL_GRACE: Duration = Duration::from_secs(30);
/// A run's text and tool calls kept for its note, at most.
const RUN_TEXT: usize = 256 * 1024;
const RUN_LOG: usize = 500;
/// Why a job doesn't run in Hermes.
const NO_HERMES_JOBS: &str = "Jobs don't run in Hermes: it runs most commands without asking. Give the job another agent (:AGENT: claude or codex), or choose OpenCode for your model in the agent settings.";
/// The first line of every run's prompt.
const FRAMING: &str = "This is an unattended run of the job";

pub struct Host {
    spawner: Box<dyn Spawner>,
    events: Sender<Event>,
    out: Box<dyn FnMut(&FromAgentd) + Send>,
    store: Store,
    harness: String,
    home: String,
    adapters: BTreeMap<String, Adapter>,
    sessions: Vec<Session>,
    requests: BTreeMap<u64, Request>,
    next_request: u64,
    next_generation: u64,
    /// The zydra MCP server sessions get: the `zydra` binary and agentd's
    /// MCP socket. `None` gives sessions no MCP server (tests).
    mcp: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// MCP helpers connected: their writer, and the session token they
    /// named once.
    connections: HashMap<u64, (std::os::unix::net::UnixStream, Option<String>)>,
    /// Tool calls the desktop hasn't answered: the connection and the
    /// helper's id.
    calls: BTreeMap<u64, (u64, Value)>,
    next_call: u64,
    /// Each harness's sign-in state and words, as last told.
    auth: BTreeMap<String, (String, String)>,
    /// The slots' choices and the running providers (`slots`).
    slots: super::slots::SlotStore,
    /// The jobs in `~/notes`, their approvals and schedule.
    scheduler: Scheduler,
    /// The plan's harness, as the desktop last warmed it: a job without
    /// `:AGENT:` runs on it.
    plan: Option<String>,
    /// Runs, oldest first, as the Feed tab lists them.
    runs: Vec<Run>,
    /// Runs in progress, by run id.
    live: BTreeMap<String, Live>,
    /// Jobs due or asked to run, waiting for a free run: id and trigger.
    queued: VecDeque<(String, Value)>,
    /// How `ask_machine` reaches another machine: ssh, the key `zydra
    /// agent key` made, and the notes folder its answers go to.
    asker: super::requests::Asker,
    /// Requests from other machines, oldest first, in memory only.
    incoming: Vec<Received>,
    /// Socket connections that brought a request: no tool calls on them.
    requesting: std::collections::HashSet<u64>,
    /// The pictures and videos the answers reference.
    media: super::media::Watcher,
}

/// The `mcpServers` of a session with `token`: the zydra MCP server, then
/// the slots' (`slots::servers`).
fn mcp_servers(mcp: Option<&(std::path::PathBuf, std::path::PathBuf)>, token: &str, slots: Vec<Value>) -> Value {
    let zydra = mcp.map(|(exe, socket)| super::mcp::server_entry(exe, socket, token));
    Value::Array(zydra.into_iter().chain(slots).collect())
}

/// The chosen slots' servers for a session: stdio ones always (every ACP
/// agent takes them), HTTP ones when the agent says it takes those.
fn slot_servers(slots: &super::slots::SlotStore, http: bool, home: &str) -> Vec<Value> {
    let exe = std::env::current_exe().unwrap_or_default();
    super::slots::servers(&slots.load(), &slots.providers(), &exe, std::path::Path::new(home)).into_iter().filter(|server| http || server["type"] != "http").collect()
}

/// The servers a job session gets: only the slot tools its `:TOOLS:`
/// names (`memory`, `knowledge`, or a running provider's recipe id),
/// never the zydra window tools.
fn job_servers(slots: &super::slots::SlotStore, tools: &[String], http: bool, home: &str) -> Vec<Value> {
    let chosen = slots.load();
    let providers = slots.providers();
    let mut picked = wire::Slots::default();
    for tool in tools {
        match tool.as_str() {
            "memory" => picked.memory = chosen.memory.clone(),
            "knowledge" => picked.knowledge = chosen.knowledge.clone(),
            recipe => match providers.iter().find(|provider| provider.recipe == recipe).map(|provider| provider.slot.as_str()) {
                Some("memory") => picked.memory = Some(recipe.to_owned()),
                Some("knowledge") => picked.knowledge = Some(recipe.to_owned()),
                Some("tools") => picked.tools.push(recipe.to_owned()),
                _ => {}
            },
        }
    }
    let exe = std::env::current_exe().unwrap_or_default();
    super::slots::servers(&picked, &providers, &exe, std::path::Path::new(home)).into_iter().filter(|server| http || server["type"] != "http").collect()
}

/// What a run's turn ending with `stop` makes of it, unless agentd ended
/// it (`ending`).
fn run_state(stop: &str, ending: Option<&'static str>) -> &'static str {
    match (ending, stop) {
        (Some(ending), _) => ending,
        (None, "end_turn") => "done",
        (None, _) => "failed",
    }
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

pub(crate) fn new_id() -> String {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        bytes = now_unix().to_le_bytes();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Host {
    /// `harness`: the default harness for new sessions. `home`: the folder
    /// of sessions without one.
    pub fn new(spawner: Box<dyn Spawner>, events: Sender<Event>, out: Box<dyn FnMut(&FromAgentd) + Send>, store: Store, harness: &str, home: &str, mcp: Option<(std::path::PathBuf, std::path::PathBuf)>) -> Self {
        let decoder = std::sync::Arc::new(super::media::Worker { exe: std::env::current_exe().unwrap_or_default() });
        let done = {
            let events = events.clone();
            Box::new(move |session, src, media| {
                let _ = events.send(Event::Media(session, src, media));
            })
        };
        let media = super::media::Watcher::new(store.dir().join("media"), decoder, super::media::Caps::here(), done);
        store.clear_asked();
        let mut host = Self {
            spawner,
            events,
            out,
            media,
            slots: super::slots::SlotStore::new(store.dir().to_owned()),
            scheduler: Scheduler::new(std::path::Path::new(home).join("notes"), std::env::var_os("PATH").unwrap_or_default(), store.dir()),
            store,
            harness: harness.to_owned(),
            home: home.to_owned(),
            adapters: BTreeMap::new(),
            sessions: Vec::new(),
            requests: BTreeMap::new(),
            next_request: 1,
            next_generation: 1,
            mcp,
            connections: HashMap::new(),
            calls: BTreeMap::new(),
            next_call: 1,
            auth: BTreeMap::new(),
            plan: None,
            runs: Vec::new(),
            live: BTreeMap::new(),
            queued: VecDeque::new(),
            asker: super::requests::Asker::new(std::path::Path::new(home), "ssh".into()),
            incoming: Vec::new(),
            requesting: std::collections::HashSet::new(),
        };
        host.restore();
        host
    }

    /// Reads jobs with `scheduler` instead (tests: a fake export).
    #[cfg(test)]
    pub(crate) fn set_scheduler(&mut self, scheduler: Scheduler) {
        self.scheduler = scheduler;
    }

    /// The index's sessions as tabs again, with their transcripts.
    fn restore(&mut self) {
        for entry in self.store.load_index() {
            let items = self.store.transcript(&entry.id);
            self.sessions.push(Session::new(entry, State::Idle));
            let session = self.sessions.last().expect("pushed");
            let message = self.session_message(session);
            (self.out)(&message);
            let id = session.entry.id.clone();
            let roots = super::media::Roots::new(&session.entry.cwd, &self.home);
            for item in items {
                (self.out)(&FromAgentd::Update { session: id.clone(), item: item.clone() });
                for message in self.media.item(&id, &roots, &item) {
                    (self.out)(&message);
                }
            }
            for message in self.media.item(&id, &roots, &Item::TurnEnd { stop: String::new() }) {
                (self.out)(&message);
            }
        }
        // Runs that were going when agentd stopped ended then.
        self.runs = self.store.load_runs();
        let mut stopped = false;
        for run in &mut self.runs {
            if matches!(run.state.as_str(), "running" | "waiting") {
                run.state = "failed".into();
                run.summary = "Zydra's agent host stopped during the run.".into();
                stopped = true;
            }
        }
        if stopped {
            self.store.save_runs(&self.runs);
        }
        self.tell_runs();
    }

    fn tell_runs(&mut self) {
        for run in self.runs.clone() {
            (self.out)(&FromAgentd::Run { run });
        }
    }

    fn session_message(&self, session: &Session) -> FromAgentd {
        FromAgentd::Session { id: session.entry.id.clone(), window: session.entry.window.clone(), title: session.entry.title.clone(), harness: session.entry.harness.clone(), state: session.state }
    }

    fn closed(session: &Session) -> FromAgentd {
        FromAgentd::Session { id: session.entry.id.clone(), window: session.entry.window.clone(), title: session.entry.title.clone(), harness: session.entry.harness.clone(), state: State::Closed }
    }

    fn save_index(&self) {
        let entries: Vec<Entry> = self.sessions.iter().map(|session| session.entry.clone()).collect();
        self.store.save_index(&entries);
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        self.sessions.iter().position(|session| session.entry.id == id)
    }

    fn set_state(&mut self, index: usize, state: State) {
        if self.sessions[index].state != state {
            self.sessions[index].state = state;
            let message = self.session_message(&self.sessions[index]);
            (self.out)(&message);
        }
    }

    /// Adds an item to a session's transcript and sends it.
    fn item(&mut self, index: usize, item: Item) {
        let id = self.sessions[index].entry.id.clone();
        (self.out)(&FromAgentd::Update { session: id.clone(), item: item.clone() });
        let roots = super::media::Roots::new(&self.sessions[index].entry.cwd, &self.home);
        for message in self.media.item(&id, &roots, &item) {
            (self.out)(&message);
        }
        if let Some(live) = self.sessions[index].run.as_ref().and_then(|run| self.live.get_mut(run)) {
            match &item {
                Item::Text { text } if live.text.len() < RUN_TEXT => {
                    live.text.push_str(text);
                    live.last.push_str(text);
                }
                Item::Tool { tool } if live.log.len() < RUN_LOG => {
                    live.log.push((tool.id.clone(), tool.status, tool.title.clone(), tool.kind.clone()));
                    live.last.clear();
                }
                Item::ToolUpdate { id, status, title, .. } => {
                    if let Some(entry) = live.log.iter_mut().rev().find(|entry| entry.0 == *id) {
                        if let Some(status) = status {
                            entry.1 = *status;
                        }
                        if let Some(title) = title {
                            entry.2.clone_from(title);
                        }
                    }
                }
                _ => {}
            }
        }
        let session = &mut self.sessions[index];
        match (&mut session.unsaved, &item) {
            (Some(Item::Text { text: held }), Item::Text { text }) | (Some(Item::Thought { text: held }), Item::Thought { text }) => held.push_str(text),
            _ => {
                if let Some(held) = session.unsaved.take() {
                    self.store.append(&id, &held);
                }
                if matches!(item, Item::Text { .. } | Item::Thought { .. }) {
                    self.sessions[index].unsaved = Some(item);
                } else {
                    self.store.append(&id, &item);
                }
            }
        }
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Desktop(message) => self.desktop(message),
            Event::DesktopGone => {}
            Event::Line(harness, generation, line) => self.line(&harness, generation, &line),
            Event::Exited(harness, generation, how) => self.exited(&harness, generation, &how),
            Event::Tick => {
                self.tick(Instant::now());
                self.schedule(Instant::now(), now_unix() as i64);
            }
            Event::McpConnected(connection, writer) => {
                self.connections.insert(connection, (writer, None));
            }
            Event::McpCall(connection, line) => self.mcp_call(connection, line),
            Event::Kept(session, note) => {
                if let Some(index) = self.index_of(&session) {
                    self.item(index, Item::Note { text: note });
                }
            }
            Event::Exported(now, result) => self.exported(now, result),
            Event::Fed(run, result) => self.fed(&run, result),
            Event::Asked(connection, id, result) => self.asked(connection, id, result),
            Event::LeftWaited { session, request } => self.left_waited(&session, request),
            Event::StopWaited { harness, generation, session, turn } => {
                if self.index_of(&session).is_some_and(|index| self.sessions[index].turn == Some(turn))
                    && let Some(adapter) = self.adapters.get_mut(&harness).filter(|adapter| adapter.generation == generation)
                    && let Some(kill) = adapter.kill.as_mut()
                {
                    adapter.stopping = true;
                    adapter.stopped_for = Some(session);
                    kill();
                }
            }
            Event::Media(session, src, media) => {
                for message in self.media.done(&session, &src, media) {
                    (self.out)(&message);
                }
            }
        }
        self.settle_runs();
        self.start_queued();
        self.settle_requests();
    }

    /// The slots as chosen and the providers running now, for the
    /// settings. New sessions get them; open ones keep theirs.
    fn tell_slots(&mut self) {
        let message = FromAgentd::Slots { slots: self.slots.load(), providers: self.slots.providers() };
        (self.out)(&message);
    }

    fn desktop(&mut self, message: ToAgentd) {
        match message {
            ToAgentd::Ask { window, title, cwd, context, text, harness } => self.ask(window, title, cwd, context, text, harness),
            ToAgentd::Warm { harness } => {
                if !self.adapters.get(&harness).is_some_and(Adapter::running) {
                    self.start(&harness);
                }
                if self.spawner.known(&harness) {
                    self.plan = Some(harness);
                }
                self.tell_slots();
                let now = now_unix() as i64;
                let jobs = self.scheduler.wire(now);
                (self.out)(&FromAgentd::Jobs { jobs });
                (self.out)(&FromAgentd::NextDue { at: self.scheduler.next_due(now) });
                self.tell_runs();
                for incoming in &self.incoming {
                    (self.out)(&FromAgentd::Request { request: incoming.request.clone() });
                }
            }
            ToAgentd::Approvals { hashes } => self.approvals(hashes),
            ToAgentd::RunNow { job } => self.run_now(&job),
            ToAgentd::Reply { run, text } => self.reply(&run, text),
            ToAgentd::SetSlots { slots } => {
                let before = self.slots.load();
                if let Err(error) = self.slots.save(&slots) {
                    (self.out)(&FromAgentd::Error { session: None, text: format!("The slots were not saved: {error}") });
                }
                // OpenCode and Hermes read their model at start: the next
                // turn starts the runner again on the new one.
                if slots.model != before.model || slots.runner != before.runner {
                    for runner in MODEL_RUNNERS {
                        if let Some(adapter) = self.adapters.get_mut(runner)
                            && adapter.running()
                        {
                            adapter.stopping = true;
                            if let Some(stop) = adapter.stop.as_mut() {
                                stop();
                            }
                        }
                    }
                }
                self.tell_slots();
            }
            ToAgentd::Cancel { session } => {
                if let Some(index) = self.index_of(&session) {
                    self.cancel(index);
                }
            }
            ToAgentd::PermissionAnswer { request, option, revision } => {
                if !self.outdated(request, option.as_deref(), revision) {
                    self.answer(request, option.as_deref());
                }
            },
            ToAgentd::ToolResult { call, content, error } => {
                if let Some((connection, id)) = self.calls.remove(&call)
                    && let Some((writer, _)) = self.connections.get_mut(&connection)
                {
                    let _ = writeln!(writer, "{}", serde_json::json!({"id": id, "content": content, "error": error}));
                }
            }
            ToAgentd::Close { session } => {
                if let Some(index) = self.index_of(&session) {
                    self.cancel(index);
                    let session = self.sessions.remove(index);
                    self.media.forget(&session.entry.id);
                    self.store.remove(&session.entry.id);
                    self.save_index();
                    (self.out)(&Self::closed(&session));
                }
            }
            ToAgentd::Switch { session, harness } => {
                if let Some(index) = self.index_of(&session) {
                    self.switch(index, &harness);
                }
            }
            ToAgentd::Remember { session } => {
                if let Some(index) = self.index_of(&session) {
                    self.keep(index, 1, true);
                }
            }
            // Requests come over the socket, where their answer goes back
            // (`Host::request`); the desktop has none to send.
            ToAgentd::Request { .. } => {}
            ToAgentd::LoadMedia { session, src } => {
                for message in self.media.load(&session, &src) {
                    (self.out)(&message);
                }
            }
        }
    }

    fn ask(&mut self, window: Option<String>, title: String, cwd: Option<String>, context: Vec<Context>, text: String, harness: Option<String>) {
        // A job's session takes replies only (`ToAgentd::Reply`).
        if window.as_deref().is_some_and(|window| wire::job_of_window(window).is_some()) {
            return;
        }
        let index = match self.sessions.iter().position(|session| session.entry.window == window) {
            Some(index) => index,
            None => {
                self.make_room();
                let now = now_unix();
                // A chosen Model runs new sessions in its runner (OpenCode
                // or Hermes) on it, else the desktop's harness (the plan's).
                let harness = match self.model_harness() {
                    Some(runner) => runner.to_owned(),
                    None => harness.filter(|harness| self.spawner.known(harness)).unwrap_or_else(|| self.harness.clone()),
                };
                let entry = Entry { id: new_id(), harness, window, title, cwd: cwd.unwrap_or_else(|| self.home.clone()), acp: None, created: now, used: now };
                self.sessions.push(Session::new(entry, State::Starting));
                let message = self.session_message(self.sessions.last().expect("pushed"));
                (self.out)(&message);
                self.sessions.len() - 1
            }
        };
        self.sessions[index].entry.used = now_unix();
        self.save_index();
        let attached = context.iter().map(Context::label).collect();
        self.item(index, Item::User { text: text.clone(), attached });
        self.sessions[index].queue.push_back(Prompt { context, text, run: None });
        self.pump(index);
    }

    /// Past [`MAX_SESSIONS`], the least recently used idle session leaves
    /// the index.
    fn make_room(&mut self) {
        while self.sessions.len() >= MAX_SESSIONS {
            let Some((index, _)) = self.sessions.iter().enumerate().filter(|(_, session)| session.turn.is_none() && session.queue.is_empty()).min_by_key(|(_, session)| session.entry.used) else { return };
            let session = self.sessions.remove(index);
            self.store.remove(&session.entry.id);
            (self.out)(&Self::closed(&session));
        }
    }

    fn running_turns(&self) -> usize {
        self.sessions.iter().filter(|session| session.turn.is_some()).count()
    }

    /// Moves session `index` on: starts its adapter, opens its agent
    /// session, sends its next prompt.
    fn pump(&mut self, index: usize) {
        let session = &self.sessions[index];
        if session.turn.is_some() || session.queue.is_empty() || session.opening.is_some() || session.switching.is_some() {
            return;
        }
        let harness = session.entry.harness.clone();
        while self.sessions[index].queue.pop_front_if(|prompt| acp::runs_as_command(&harness, &prompt.text)).is_some() {
            let label = self.spawner.label(&harness);
            let session = Some(self.sessions[index].entry.id.clone());
            (self.out)(&FromAgentd::Error { session, text: format!("{label} takes a message that starts with / as a command, and a command can act without asking you, so Zydra didn't send it. Start the message with a word.") });
        }
        if self.sessions[index].queue.is_empty() {
            self.set_state(index, State::Idle);
            return;
        }
        if !self.adapters.get(&harness).is_some_and(Adapter::running) && !self.start(&harness) {
            return;
        }
        let http = self.adapters.get(&harness).is_some_and(|adapter| adapter.caps.mcp_http);
        let adapter = self.adapters.get_mut(&harness).expect("started");
        if !adapter.ready {
            self.set_state(index, State::Starting);
            return;
        }
        adapter.last_active = Instant::now();
        if !self.sessions[index].open {
            let mcp = self.servers_for(index, http);
            let adapter = self.adapters.get_mut(&harness).expect("started");
            let session = &mut self.sessions[index];
            let id = session.entry.id.clone();
            let cwd = session.entry.cwd.clone();
            session.opening = Some(match session.entry.acp.clone() {
                Some(acp) if adapter.caps.resume_session => adapter.request("session/resume", acp::load_session_params(&acp, &cwd, &mcp), Pending::Load(id, true)),
                Some(acp) if adapter.caps.load_session => {
                    session.replaying = true;
                    adapter.request("session/load", acp::load_session_params(&acp, &cwd, &mcp), Pending::Load(id, false))
                }
                acp => {
                    session.summarise |= acp.is_some();
                    adapter.request("session/new", acp::new_session_params(&cwd, &mcp), Pending::New(id))
                }
            });
            self.set_state(index, State::Starting);
            return;
        }
        if self.running_turns() >= MAX_RUNNING {
            self.item(index, Item::Note { text: format!("Waiting: {MAX_RUNNING} turns are running on this desktop.") });
            return;
        }
        let session = &mut self.sessions[index];
        let prompt = session.queue.pop_front().expect("not empty");
        session.task = prompt.text.chars().take(60).collect();
        session.run = prompt.run;
        let mut context = prompt.context;
        if std::mem::take(&mut session.summarise) {
            let summary = self.summary(index);
            context.insert(0, Context::Text { uri: format!("zydra://session/{}/summary", self.sessions[index].entry.id), text: summary });
        }
        let adapter = self.adapters.get_mut(&harness).expect("started");
        let (blocks, as_text) = acp::prompt_blocks(&context, &prompt.text, adapter.caps.embedded_context, adapter.caps.image);
        let session = &mut self.sessions[index];
        let acp_id = session.entry.acp.clone().unwrap_or_default();
        let id = session.entry.id.clone();
        let turn = adapter.request("session/prompt", serde_json::json!({"sessionId": acp_id, "prompt": blocks}), Pending::Prompt(id));
        self.sessions[index].turn = Some(turn);
        if as_text && !context.is_empty() {
            self.item(index, Item::Note { text: "Context sent as text: this agent takes no embedded resources.".into() });
        }
        self.set_state(index, State::Running);
    }

    /// The session's turns from its transcript: your text and the agent's
    /// answer, oldest first.
    fn turns(&self, index: usize) -> Vec<(String, String)> {
        let mut turns: Vec<(String, String)> = Vec::new();
        for item in self.store.transcript(&self.sessions[index].entry.id) {
            match item {
                Item::User { text, .. } => turns.push((text, String::new())),
                Item::Text { text } => {
                    if let Some((_, agent)) = turns.last_mut() {
                        agent.push_str(&text);
                    }
                }
                _ => {}
            }
        }
        turns
    }

    /// Keeps session `index`'s last `last` turns in the Memory slot's
    /// recipe, off the event loop; `asked`: you pressed Remember, so a
    /// missing memory says so (the automatic retain stays quiet).
    fn keep(&mut self, index: usize, last: usize, asked: bool) {
        let slots = self.slots.load();
        let providers = self.slots.providers();
        let Some(provider) = super::slots::memory_provider(&slots, &providers) else {
            if asked {
                self.item(index, Item::Note { text: "No memory is chosen: pick one in the agent settings while its recipe runs.".into() });
            }
            return;
        };
        let turns = self.turns(index);
        if turns.is_empty() {
            return;
        }
        let from = turns.len().saturating_sub(last);
        let content = super::memory::content(&turns[from..], &self.sessions[index].entry.title);
        let id = self.sessions[index].entry.id.clone();
        let document = format!("zydra-agentd/{id}/{}", turns.len());
        let (url, name) = (provider.url.clone(), provider.name.clone());
        let events = self.events.clone();
        std::thread::spawn(move || {
            let note = match super::memory::retain(&url, &content, &document) {
                Ok(()) if asked => format!("Kept in {name}."),
                Ok(()) => format!("The last {last} turns were kept in {name}."),
                Err(why) => format!("{name} didn't keep it: {why}"),
            };
            let _ = events.send(Event::Kept(id, note));
        });
    }

    /// The transcript in short, for an agent session that starts fresh.
    fn summary(&self, index: usize) -> String {
        let mut text = String::from("Earlier in this chat (from Zydra's transcript; this agent session is new):\n");
        let mut turns: Vec<String> = Vec::new();
        for (you, agent) in self.turns(index) {
            turns.push(format!("User: {you}"));
            if !agent.is_empty() {
                turns.push(format!("Agent: {agent}"));
            }
        }
        let skip = turns.len().saturating_sub(SUMMARY_ITEMS);
        for turn in &turns[skip..] {
            text.push_str(zydra_agent_ui::text::cap(turn, 2000));
            text.push('\n');
        }
        text
    }

    /// The harness the Model slot runs in while a model is chosen and its
    /// recipe runs: OpenCode, or Hermes when the slots say so.
    fn model_harness(&self) -> Option<&'static str> {
        let slots = self.slots.load();
        super::slots::model_provider(&slots, &self.slots.providers())?;
        Some(if slots.runner.as_deref() == Some("hermes") { "hermes" } else { "opencode" })
    }

    /// Session `index`'s next message goes to `harness` (`model`: the
    /// Model slot's runner) in a new agent session that starts with the
    /// transcript's summary.
    fn switch(&mut self, index: usize, harness: &str) {
        let harness = match harness {
            "model" => match self.model_harness() {
                Some(runner) => runner,
                None => {
                    self.item(index, Item::Note { text: "No model is chosen: pick one in the agent settings while its recipe runs.".into() });
                    return;
                }
            },
            other if self.spawner.known(other) => other,
            _ => return,
        };
        let session = &mut self.sessions[index];
        if session.entry.harness == harness {
            return;
        }
        if session.turn.is_some() || session.opening.is_some() || session.switching.is_some() {
            self.item(index, Item::Note { text: "Stop the running turn first, then switch.".into() });
            return;
        }
        session.entry.harness = harness.to_owned();
        session.entry.acp = None;
        session.open = false;
        session.summarise = true;
        let label = self.spawner.label(harness);
        self.save_index();
        let message = self.session_message(&self.sessions[index]);
        (self.out)(&message);
        self.item(index, Item::Note { text: format!("Switched to {label}: your next message starts a new session there, with this chat summarised.") });
    }

    /// What `harness`'s adapter needs in its environment: OpenCode and
    /// Hermes the Model slot's server and the model it lists first, Codex
    /// the settings its own commands ask by.
    fn adapter_env(&self, harness: &str) -> Result<Vec<(String, String)>, String> {
        if harness == "codex" {
            return Ok(vec![("CODEX_CONFIG".to_owned(), acp::codex_config(std::env::var("CODEX_CONFIG").ok().as_deref()))]);
        }
        if !MODEL_RUNNERS.contains(&harness) {
            return Ok(Vec::new());
        }
        let providers = self.slots.providers();
        let Some(provider) = super::slots::model_provider(&self.slots.load(), &providers) else {
            return Err("No model is chosen: pick one in the agent settings while its recipe runs.".into());
        };
        let model = super::slots::first_model(&provider.url).map_err(|why| format!("{} at {} gave no model: {why}", provider.name, provider.url))?;
        if harness == "hermes" {
            let home = self.store.dir().join("hermes");
            super::slots::hermes_home(&home, provider, &model).map_err(|error| format!("Hermes' settings were not written: {error}"))?;
            return Ok(vec![("HERMES_HOME".to_owned(), home.to_string_lossy().into_owned())]);
        }
        Ok(vec![("OPENCODE_CONFIG_CONTENT".to_owned(), super::slots::opencode_config(provider, &model, &format!("zydra-{}", new_id())))])
    }

    /// Starts `harness`'s adapter and sends `initialize`; `false` when it
    /// can't start (the sessions waiting on it are told why).
    fn start(&mut self, harness: &str) -> bool {
        // The process before stopped reading, and its end is still on its
        // way here: the sessions it had open aren't open in the next one.
        if let Some(adapter) = self.adapters.get_mut(harness).filter(|adapter| adapter.live) {
            if let Some(stop) = adapter.stop.as_mut() {
                stop();
            }
            self.ended(harness, "it closed its input");
        }
        let now = Instant::now();
        // No model to run on is no missing adapter: the chat says why
        // without an Install button.
        let env = self.adapter_env(harness);
        let unready = env.is_err();
        let adapter = self.adapters.entry(harness.to_owned()).or_insert_with(Adapter::new);
        while adapter.crashes.front().is_some_and(|crash| now.duration_since(*crash) > CRASH_WINDOW) {
            adapter.crashes.pop_front();
        }
        let label = self.spawner.label(harness);
        let refused = if adapter.crashes.len() > MAX_CRASHES {
            Some(format!("{label} stopped {} times in 5 minutes; Zydra won't start it again for a while. See the agent log: ~/.local/state/zydra/agentd.log", adapter.crashes.len()))
        } else {
            match env.and_then(|env| self.spawner.spawn(harness, &env)) {
                Ok(spawned) => {
                    let generation = self.next_generation;
                    self.next_generation += 1;
                    let Spawned { stdin, stdout, stop, kill, wait } = spawned;
                    adapter.generation = generation;
                    adapter.live = true;
                    adapter.stdin = Some(stdin);
                    adapter.stop = Some(stop);
                    adapter.kill = Some(kill);
                    adapter.ready = false;
                    adapter.stopping = false;
                    adapter.pending.clear();
                    adapter.next_id = 1;
                    adapter.last_active = now;
                    let events = self.events.clone();
                    let name = harness.to_owned();
                    std::thread::spawn(move || {
                        for line in Lines::new(BufReader::new(stdout), &name) {
                            if events.send(Event::Line(name.clone(), generation, line)).is_err() {
                                return;
                            }
                        }
                        let how = wait();
                        let _ = events.send(Event::Exited(name, generation, how));
                    });
                    adapter.request("initialize", acp::initialize_params(), Pending::Initialize);
                    None
                }
                Err(why) => Some(why),
            }
        };
        let Some(why) = refused else {
            // Installed since (the chat's Install): the adapter tells its
            // sign-in state next.
            if self.auth.get(harness).is_some_and(|(state, _)| state == "missing" || state == "error") {
                self.auth(harness, Some("starting"), Some(""));
            }
            return true;
        };
        self.auth(harness, Some(if unready { "error" } else { "missing" }), Some(&why));
        let waiting: Vec<usize> = (0..self.sessions.len()).filter(|&index| self.sessions[index].entry.harness == harness && !self.sessions[index].queue.is_empty()).collect();
        for index in waiting {
            self.sessions[index].queue.clear();
            self.item(index, Item::TurnEnd { stop: "error".into() });
            let id = self.sessions[index].entry.id.clone();
            (self.out)(&FromAgentd::Error { session: Some(id), text: why.clone() });
            self.set_state(index, State::Failed);
        }
        false
    }

    fn line(&mut self, harness: &str, generation: u64, line: &str) {
        if self.adapters.get(harness).is_none_or(|adapter| adapter.generation != generation) {
            return;
        }
        match acp::parse(line) {
            Some(Incoming::Response { id, result }) => self.response(harness, id, result),
            Some(Incoming::Request { id, method, params }) => self.agent_request(harness, generation, id, &method, &params),
            Some(Incoming::Notification { method, params }) => {
                match method.as_str() {
                    "session/update" => self.update(&params),
                    // Claude Code's adapter: the sign-in state, and its words.
                    "auth/status_update" => self.auth(harness, params["state"].as_str(), None),
                    "_auth/status_update" => self.auth(harness, None, params["authStatus"]["label"].as_str()),
                    _ => {}
                }
            }
            None => {}
        }
    }

    fn session_of_acp(&self, acp: &str) -> Option<usize> {
        // Two saved sessions can carry one id: the one the running adapter
        // has open is meant, first the one whose turn runs.
        let of = |wanted: fn(&Session) -> bool| self.sessions.iter().position(|session| session.entry.acp.as_deref() == Some(acp) && wanted(session));
        of(|session| session.turn.is_some()).or_else(|| of(|session| session.open)).or_else(|| of(|session| session.opening.is_some() || session.switching.is_some())).or_else(|| of(|_| true))
    }

    fn update(&mut self, params: &Value) {
        let Some(index) = params["sessionId"].as_str().and_then(|acp| self.session_of_acp(acp)) else { return };
        if self.sessions[index].replaying {
            return;
        }
        let update = &params["update"];
        if let Some((mode, itself)) = acp::mode_update(update) {
            self.mode_changed(index, mode, itself);
            return;
        }
        if update["sessionUpdate"] == "agent_message_chunk" {
            let id = self.sessions[index].entry.id.clone();
            if let Some((text, messages)) = self.media.image_block(&id, &update["content"]) {
                self.item(index, Item::Text { text });
                for message in messages {
                    (self.out)(&message);
                }
                return;
            }
        }
        if let Some(item) = acp::update_item(update) {
            self.item(index, item);
        }
        self.revise(index, update);
    }

    /// The agent changed a call of session `index` that you are still asked
    /// about: the card says what it is now and has to be read again. A new
    /// status or output changes nothing you are asked.
    fn revise(&mut self, index: usize, update: &Value) {
        let Some(call) = update["toolCallId"].as_str().filter(|_| matches!(update["sessionUpdate"].as_str(), Some("tool_call" | "tool_call_update"))) else { return };
        let session = &self.sessions[index].entry.id;
        let open: Vec<u64> = self.requests.iter().filter(|(_, asked)| asked.session == *session && asked.params["toolCall"]["toolCallId"] == call).map(|(id, _)| *id).collect();
        for request in open {
            let Some(asked) = self.requests.get_mut(&request) else { continue };
            let mut changed = false;
            for key in ["title", "kind", "rawInput", "content", "locations"] {
                // ACP: what an update leaves out is as it was.
                if let Some(new) = update.get(key).filter(|new| !new.is_null() && asked.params["toolCall"][key] != **new) {
                    asked.params["toolCall"][key] = new.clone();
                    changed = true;
                }
            }
            if !changed {
                continue;
            }
            asked.revision += 1;
            let (params, revision, session) = (asked.params.clone(), asked.revision, asked.session.clone());
            let expires = asked.unattended.as_ref().and_then(|unattended| {
                let left = unattended.wait.saturating_sub(unattended.asked.elapsed()).as_secs();
                i64::try_from(now_unix().saturating_add(left)).ok()
            });
            let (tool, options, risk) = self.card(index, request, &params);
            (self.out)(&FromAgentd::PermissionChanged { request, revision, session, tool, options, risk, expires });
        }
    }

    /// Whether `option` allows request `request` as it was before its call
    /// changed: the change was on its way to the desktop, whose card comes
    /// back with it. A refusal is one for any text.
    fn outdated(&self, request: u64, option: Option<&str>, revision: u32) -> bool {
        let (Some(asked), Some(option)) = (self.requests.get(&request), option) else { return false };
        revision != asked.revision && !acp::choices(&asked.params).iter().any(|choice| choice.id == option && choice.kind.starts_with("reject"))
    }

    /// What the desktop shows of request `request` with `params`: the call,
    /// its options, and in a job's session, which is unattended, a risk
    /// level from what the call does and no "always" answer.
    fn card(&self, index: usize, request: u64, params: &Value) -> (wire::Tool, Vec<wire::Choice>, Option<u8>) {
        let mut tool = acp::asked_tool(&params["toolCall"]);
        // Past any real command: the rest is in a file, so nothing has to be
        // approved unread.
        if tool.detail_cut > Some(0)
            && let Some(path) = self.store.keep_asked(request, &params["toolCall"]["rawInput"])
        {
            tool.content.push(wire::ToolContent::Text { text: format!("The whole input is in {} until you answer.", path.display()), more: 0 });
        }
        let mut options = acp::choices(params);
        let risk = self.sessions[index].job().is_some().then(|| {
            options.retain(|choice| !choice.kind.ends_with("_always"));
            let place = super::risk::Place { folder: &self.scheduler.notes, cwd: std::path::Path::new(&self.sessions[index].entry.cwd), home: std::path::Path::new(&self.home) };
            super::risk::level(&tool, &place)
        });
        (tool, options, risk)
    }

    fn response(&mut self, harness: &str, id: u64, result: Result<Value, String>) {
        let Some(adapter) = self.adapters.get_mut(harness) else { return };
        let Some(pending) = adapter.pending.remove(&id) else { return };
        adapter.last_active = Instant::now();
        match pending {
            Pending::Initialize => match result {
                Ok(result) if !acp::known_version(harness, &result) => {
                    let label = self.spawner.label(harness);
                    let what = if harness == "codex" { "Codex's adapter" } else { label.as_str() };
                    let version = zydra_agent_ui::text::cut(result["agentInfo"]["version"].as_str().unwrap_or("of no version"), 32);
                    let text = format!("Zydra doesn't know how to make {what} {version} ask you before it acts, so it isn't used. You need {}. Install it with: {}. If yours is newer than that, update Zydra.", acp::needed(harness), self.spawner.install(harness));
                    self.fail_harness(harness, &text);
                }
                Ok(result) => {
                    adapter.caps = AgentCaps::read(&result);
                    adapter.ready = true;
                    self.pump_harness(harness);
                }
                Err(why) => {
                    let label = self.spawner.label(harness);
                    self.fail_harness(harness, &format!("{label} didn't start: {why}"));
                }
            },
            Pending::New(session) => {
                let Some(index) = self.answered(harness, &session, id) else { return };
                match result.as_ref().ok().and_then(|result| result["sessionId"].as_str()) {
                    Some(acp) => {
                        self.sessions[index].entry.acp = Some(acp.to_owned());
                        self.save_index();
                        let result = result.unwrap_or_default();
                        if harness == "hermes" {
                            self.item(index, Item::Note { text: zydra_agent_ui::context::HERMES_ASKS.into() });
                        }
                        self.opened(harness, index, &result);
                    }
                    None => {
                        let why = result.err().unwrap_or_else(|| "no session id".into());
                        self.fail_session(index, &format!("The agent didn't open a session: {why}"));
                    }
                }
            }
            Pending::Load(session, resumed) => {
                let Some(index) = self.answered(harness, &session, id) else { return };
                self.sessions[index].replaying = false;
                if let Ok(result) = result {
                    self.opened(harness, index, &result);
                    return;
                }
                // Load, then a new session with the transcript's summary,
                // as the spec orders them.
                let http = self.adapters.get(harness).is_some_and(|adapter| adapter.caps.mcp_http);
                let mcp = self.servers_for(index, http);
                let adapter = self.adapters.get_mut(harness).expect("live");
                let session = &mut self.sessions[index];
                let id = session.entry.id.clone();
                let cwd = session.entry.cwd.clone();
                if resumed && adapter.caps.load_session {
                    let acp = session.entry.acp.clone().unwrap_or_default();
                    session.replaying = true;
                    session.opening = Some(adapter.request("session/load", acp::load_session_params(&acp, &cwd, &mcp), Pending::Load(id, false)));
                    return;
                }
                session.summarise = true;
                session.opening = Some(adapter.request("session/new", acp::new_session_params(&cwd, &mcp), Pending::New(id)));
            }
            Pending::Mode(session) => {
                let Some(index) = self.index_of(&session).filter(|&index| self.sessions[index].entry.harness == harness) else { return };
                let Some(switching) = self.sessions[index].switching.take_if(|switching| switching.request == id) else { return };
                match (result, switching.elsewhere) {
                    (Ok(_), None) => {
                        self.sessions[index].open = true;
                        self.pump(index);
                    }
                    (Ok(_), Some(mode)) => self.not_asking(index, &format!("it went to its mode {mode} instead")),
                    (Err(why), _) => self.not_asking(index, &why),
                }
            }
            Pending::Prompt(session) => {
                let Some(index) = self.index_of(&session) else { return };
                if self.sessions[index].turn != Some(id) {
                    return;
                }
                self.sessions[index].turn = None;
                let run = self.sessions[index].run.take();
                let stop = match &result {
                    Ok(result) => result["stopReason"].as_str().unwrap_or("end_turn").to_owned(),
                    Err(_) => "error".to_owned(),
                };
                if let Err(why) = result {
                    let id = self.sessions[index].entry.id.clone();
                    (self.out)(&FromAgentd::Error { session: Some(id), text: why });
                }
                self.end_requests(|request| request.session == session);
                self.item(index, Item::TurnEnd { stop: stop.clone() });
                if let Some(run) = run {
                    let ending = self.live.get(&run).and_then(|live| live.ending);
                    self.finish_run(&run, run_state(&stop, ending));
                }
                // Every EVERY turns, the turns since go to the Memory slot
                // (a job's session only through its `:TOOLS:`).
                if stop == "end_turn" && self.sessions[index].job().is_none() && self.turns(index).len().is_multiple_of(super::memory::EVERY) {
                    self.keep(index, super::memory::EVERY, false);
                }
                self.set_state(index, State::Idle);
                self.pump(index);
                // A turn ending frees room for a waiting session.
                for other in 0..self.sessions.len() {
                    if self.running_turns() >= MAX_RUNNING {
                        break;
                    }
                    self.pump(other);
                }
            }
        }
    }

    /// The session `harness` answered request `id` (`session/new`, `load` or
    /// `resume`) for, if it still waits for that answer: a job's session can
    /// have gone to another harness since.
    fn answered(&mut self, harness: &str, session: &str, id: u64) -> Option<usize> {
        let index = self.index_of(session)?;
        let session = &mut self.sessions[index];
        (session.entry.harness == harness && session.opening == Some(id)).then(|| {
            session.opening = None;
            index
        })
    }

    /// The agent opened session `index` (`result`: session/new's, load's or
    /// resume's). Its first prompt goes out only once it is in a mode known
    /// to ask you before it acts (`acp::asking`).
    fn opened(&mut self, harness: &str, index: usize, result: &Value) {
        let asking = acp::asking(harness, result);
        let session = &mut self.sessions[index];
        match asking {
            acp::Asking::Configured => session.asking = None,
            acp::Asking::Now(mode) => session.asking = Some(mode),
            acp::Asking::After(mode) => {
                session.asking = Some(mode);
                self.switch_to_asking(index);
                return;
            }
            acp::Asking::Never(offered) => {
                self.not_asking(index, &format!("it offers none of the modes Zydra knows to ask: {offered}"));
                return;
            }
        }
        session.open = true;
        self.pump(index);
    }

    fn switch_to_asking(&mut self, index: usize) {
        let session = &mut self.sessions[index];
        let Some(mode) = session.asking.clone() else { return };
        let (id, acp_id) = (session.entry.id.clone(), session.entry.acp.clone().unwrap_or_default());
        if let Some(adapter) = self.adapters.get_mut(&session.entry.harness) {
            let request = adapter.request("session/set_mode", serde_json::json!({"sessionId": acp_id, "modeId": mode}), Pending::Mode(id));
            session.switching = Some(Switching { request, since: Instant::now(), elsewhere: None });
        }
    }

    /// Session `index`'s agent said it is in `mode` now (`itself`: in an
    /// update about the mode, `acp::mode_update`). Out of the modes that
    /// ask, it is switched back.
    fn mode_changed(&mut self, index: usize, mode: &str, itself: bool) {
        let session = &mut self.sessions[index];
        let Some(asking) = session.asking.as_deref() else { return };
        let asks = acp::asks_in(&session.entry.harness, asking, mode);
        if let Some(switching) = session.switching.as_mut() {
            if itself {
                switching.elsewhere = (!asks).then(|| zydra_agent_ui::text::cut(mode, 64));
            }
            return;
        }
        if asks || !session.open {
            return;
        }
        let label = self.spawner.label(&session.entry.harness);
        let mode = zydra_agent_ui::text::cut(mode, 64);
        self.switch_to_asking(index);
        let session = &self.sessions[index];
        if let (Some(switching), true) = (&session.switching, session.turn.is_some()) {
            let (session, request, events) = (session.entry.id.clone(), switching.request, self.events.clone());
            std::thread::spawn(move || {
                std::thread::sleep(LEFT_WAIT);
                let _ = events.send(Event::LeftWaited { session, request });
            });
        }
        self.item(index, Item::Note { text: format!("{label} went to its mode {mode}, which doesn't ask you first. Zydra is switching it back.") });
    }

    /// An agent that left its asking mode in a turn hasn't confirmed the
    /// switch back. Once the turn is over nothing runs unasked, and the next
    /// message waits for the answer ([`SWITCH_WAIT`]).
    fn left_waited(&mut self, session: &str, request: u64) {
        let Some(index) = self.index_of(session).filter(|index| self.sessions[*index].turn.is_some()) else { return };
        if self.sessions[index].switching.take_if(|switching| switching.request == request).is_some() {
            self.not_asking(index, &format!("no answer in {} seconds", LEFT_WAIT.as_secs()));
        }
    }

    /// Session `index`'s agent isn't in a mode that asks, and `why`: it gets
    /// no prompt, and a running turn stops. The next message tries again.
    fn not_asking(&mut self, index: usize, why: &str) {
        let session = &mut self.sessions[index];
        session.open = false;
        let label = self.spawner.label(&session.entry.harness);
        let head = format!("{label} didn't switch to asking you before it acts ({why})");
        let harness = session.entry.harness.clone();
        let tested = format!("Zydra was tried with {}: if yours is another version, install that one, or update Zydra.", acp::tested(&harness));
        let Some(turn) = session.turn else {
            self.fail_session(index, &format!("{head}, so Zydra didn't send it your message. {tested}"));
            return;
        };
        let id = session.entry.id.clone();
        self.cancel(index);
        (self.out)(&FromAgentd::Error { session: Some(id.clone()), text: format!("{head}, so Zydra stopped it. {tested}") });
        // It acts unasked for as long as the turn goes on.
        let generation = self.adapters.get(&harness).map_or(0, |adapter| adapter.generation);
        let events = self.events.clone();
        std::thread::spawn(move || {
            std::thread::sleep(STOP_WAIT);
            let _ = events.send(Event::StopWaited { harness, generation, session: id, turn });
        });
    }

    fn pump_harness(&mut self, harness: &str) {
        for index in 0..self.sessions.len() {
            if self.sessions[index].entry.harness == harness {
                self.pump(index);
            }
        }
    }

    fn fail_session(&mut self, index: usize, why: &str) {
        let session = &mut self.sessions[index];
        session.queue.clear();
        session.turn = None;
        session.opening = None;
        session.switching = None;
        let id = session.entry.id.clone();
        self.item(index, Item::TurnEnd { stop: "error".into() });
        (self.out)(&FromAgentd::Error { session: Some(id), text: why.to_owned() });
        self.set_state(index, State::Idle);
    }

    fn fail_harness(&mut self, harness: &str, why: &str) {
        if let Some(adapter) = self.adapters.get_mut(harness) {
            adapter.stopping = true;
            if let Some(stop) = adapter.stop.as_mut() {
                stop();
            }
        }
        for index in 0..self.sessions.len() {
            if self.sessions[index].entry.harness == harness && (!self.sessions[index].queue.is_empty() || self.sessions[index].turn.is_some()) {
                self.fail_session(index, why);
            }
        }
    }

    fn agent_request(&mut self, harness: &str, generation: u64, id: Value, method: &str, params: &Value) {
        let session = params["sessionId"].as_str().and_then(|acp| self.session_of_acp(acp));
        match (method, session) {
            ("session/request_permission", Some(index)) => {
                let request = self.next_request;
                self.next_request += 1;
                let session = self.sessions[index].entry.id.clone();
                let (tool, options, risk) = self.card(index, request, params);
                // A job's request waits only so long, then it is refused.
                let (unattended, expires) = match self.sessions[index].job().map(str::to_owned) {
                    Some(job) => {
                        let wait = self.scheduler.job(&job).map_or(super::jobs::DEFAULT_WAIT, |job| job.wait);
                        let reject = options.iter().find(|choice| choice.kind == "reject_once").map(|choice| choice.id.clone());
                        let allowed = options.iter().map(|choice| choice.id.clone()).collect();
                        let expires = i64::try_from(now_unix().saturating_add(wait)).ok();
                        (Some(Unattended { allowed, reject, asked: Instant::now(), wait: Duration::from_secs(wait) }), expires)
                    }
                    None => (None, None),
                };
                self.requests.insert(request, Request { harness: harness.to_owned(), generation, id, session: session.clone(), params: params.clone(), revision: 0, unattended, machine: None });
                (self.out)(&FromAgentd::Permission { request, session, tool, options, risk, expires });
                if let Some(run) = self.sessions[index].run.clone() {
                    self.set_run_state(&run, "waiting");
                }
            }
            _ => {
                let line = acp::error_response(&id, acp::METHOD_NOT_FOUND, "Zydra offers no file system or terminal to agents");
                if let Some(adapter) = self.adapters.get_mut(harness) {
                    adapter.send(&line);
                }
            }
        }
    }

    fn answer(&mut self, request: u64, option: Option<&str>) {
        // An unattended request takes only the options it offered.
        if let (Some(asked), Some(option)) = (self.requests.get(&request), option)
            && asked.unattended.as_ref().is_some_and(|unattended| !unattended.allowed.iter().any(|allowed| allowed == option))
        {
            return;
        }
        let Some(asked) = self.requests.remove(&request) else { return };
        self.store.drop_asked(request);
        if let Some(machine) = asked.machine {
            self.machine_answer(machine, option == Some(SEND));
            return;
        }
        let session = asked.session.clone();
        if let Some(adapter) = self.adapters.get_mut(&asked.harness).filter(|adapter| adapter.generation == asked.generation) {
            let line = acp::response(&asked.id, acp::permission_outcome(option));
            adapter.send(&line);
        }
        // Answered: the run goes on.
        if !self.requests.values().any(|request| request.session == session)
            && let Some(run) = self.index_of(&session).and_then(|index| self.sessions[index].run.clone())
        {
            self.set_run_state(&run, "running");
        }
    }

    /// Answers "cancelled" to every request `which` picks and tells the
    /// desktop they're gone.
    fn end_requests(&mut self, which: impl Fn(&Request) -> bool) {
        let gone: Vec<u64> = self.requests.iter().filter(|(_, request)| which(request)).map(|(id, _)| *id).collect();
        for id in gone {
            self.answer(id, None);
            (self.out)(&FromAgentd::PermissionGone { request: id });
        }
    }

    /// Esc on a running turn: `session/cancel`, open permission requests
    /// answered "cancelled" as ACP asks; the turn ends when the agent
    /// answers the prompt with `cancelled`.
    fn cancel(&mut self, index: usize) {
        let session = &mut self.sessions[index];
        session.queue.clear();
        if session.turn.is_none() {
            return;
        }
        let id = session.entry.id.clone();
        let acp_id = session.entry.acp.clone().unwrap_or_default();
        self.end_requests(|request| request.session == id);
        let harness = self.sessions[index].entry.harness.clone();
        if let Some(adapter) = self.adapters.get_mut(&harness) {
            adapter.send(&acp::notification("session/cancel", serde_json::json!({"sessionId": acp_id})));
        }
    }

    fn exited(&mut self, harness: &str, generation: u64, how: &str) {
        if self.adapters.get(harness).is_none_or(|adapter| adapter.generation != generation || !adapter.live) {
            return;
        }
        self.ended(harness, how);
        // A message that waited for it starts the next one (the crash rule
        // caps it).
        self.pump_harness(harness);
    }

    /// `harness`'s process is gone: nothing is open in it any more, and its
    /// running turns end.
    fn ended(&mut self, harness: &str, how: &str) {
        let Some(adapter) = self.adapters.get_mut(harness) else { return };
        let generation = adapter.generation;
        adapter.live = false;
        adapter.stdin = None;
        adapter.stop = None;
        adapter.kill = None;
        adapter.ready = false;
        adapter.pending.clear();
        let crashed = !std::mem::take(&mut adapter.stopping);
        let stopped_for = adapter.stopped_for.take();
        let now = Instant::now();
        if crashed {
            adapter.crashes.push_back(now);
        }
        let recent = adapter.crashes.iter().filter(|crash| now.duration_since(**crash) <= CRASH_WINDOW).count();
        let gave_up = recent > MAX_CRASHES;
        let generation_requests = |request: &Request| request.generation == generation && request.harness == harness;
        self.end_requests(generation_requests);
        let label = self.spawner.label(harness);
        for index in 0..self.sessions.len() {
            if self.sessions[index].entry.harness != harness {
                continue;
            }
            let session = &mut self.sessions[index];
            session.open = false;
            session.opening = None;
            session.switching = None;
            session.replaying = false;
            if session.turn.take().is_some() {
                session.queue.clear();
                self.item(index, Item::TurnEnd { stop: "error".into() });
                let id = self.sessions[index].entry.id.clone();
                let next = if gave_up { format!("It stopped {recent} times in 5 minutes, so Zydra won't start it again for a while. See ~/.local/state/zydra/agentd.log.") } else { "It starts again with your next message.".to_owned() };
                let text = match &stopped_for {
                    Some(session) if *session == id => format!("{label} went on after Zydra stopped its turn, so Zydra ended it. {next}"),
                    Some(_) => format!("{label} went on without asking in another chat, so Zydra ended it, and this chat's turn with it. {next}"),
                    None => format!("{label} stopped ({how}). {next}"),
                };
                (self.out)(&FromAgentd::Error { session: Some(id), text });
                self.set_state(index, State::Idle);
            }
        }
    }

    /// Gives up on switches to asking past [`SWITCH_WAIT`], and stops
    /// adapters with no turn running for [`IDLE_STOP`].
    fn tick(&mut self, now: Instant) {
        for index in 0..self.sessions.len() {
            if self.sessions[index].switching.take_if(|switching| now.duration_since(switching.since) >= SWITCH_WAIT).is_some() {
                self.not_asking(index, &format!("no answer in {} seconds", SWITCH_WAIT.as_secs()));
            }
        }
        for (harness, adapter) in &mut self.adapters {
            let busy = self.sessions.iter().any(|session| &session.entry.harness == harness && (session.turn.is_some() || session.opening.is_some() || session.switching.is_some()));
            if adapter.running() && !busy && now.duration_since(adapter.last_active) >= IDLE_STOP {
                adapter.stopping = true;
                if let Some(stop) = adapter.stop.as_mut() {
                    stop();
                }
            }
        }
        self.check_runs(now);
    }

    /// A harness's sign-in state or words changed: the desktop hears the
    /// whole of it.
    fn auth(&mut self, harness: &str, state: Option<&str>, label: Option<&str>) {
        let known = self.auth.entry(harness.to_owned()).or_default();
        if let Some(state) = state {
            known.0 = state.to_owned();
        }
        if let Some(label) = label {
            known.1 = zydra_agent_ui::text::cap(label, 500).to_owned();
        }
        let message = FromAgentd::Auth { harness: harness.to_owned(), state: known.0.clone(), label: known.1.clone() };
        (self.out)(&message);
    }

    /// A line from agentd's socket: from an MCP helper, first the token
    /// that names its session, then tool calls, each passed to the desktop
    /// with the session's turn and task (`ask_machine` is agentd's own);
    /// from `zydra agentd request`, one request from another machine.
    fn mcp_call(&mut self, connection: u64, line: Value) {
        if self.requesting.contains(&connection) {
            return;
        }
        let Some((writer, token)) = self.connections.get_mut(&connection) else { return };
        let Some(named) = token.clone() else {
            if let Ok(ToAgentd::Request { from, text }) = serde_json::from_value(line.clone()) {
                self.requesting.insert(connection);
                self.request(connection, from, text);
                return;
            }
            *token = line["token"].as_str().map(str::to_owned);
            return;
        };
        let id = line["id"].clone();
        let Some(index) = self.sessions.iter().position(|session| session.token == named) else {
            let _ = writeln!(writer, "{}", serde_json::json!({"id": id, "content": [{"type": "text", "text": "This session has ended."}], "error": true}));
            return;
        };
        if line["tool"] == "ask_machine" {
            self.ask_machine(connection, id, index, &line["args"]);
            return;
        }
        let session = &self.sessions[index];
        let call = self.next_call;
        self.next_call += 1;
        self.calls.insert(call, (connection, id));
        let message = FromAgentd::Tool { call, session: session.entry.id.clone(), turn: session.turn.unwrap_or(0), task: session.task.clone(), tool: line["tool"].as_str().unwrap_or("").to_owned(), args: line["args"].clone() };
        (self.out)(&message);
    }

    /// Answers MCP call `id` on `connection`.
    fn tool_answer(&mut self, connection: u64, id: &Value, text: &str, error: bool) {
        if let Some((writer, _)) = self.connections.get_mut(&connection) {
            let _ = writeln!(writer, "{}", serde_json::json!({"id": id, "content": [{"type": "text", "text": text}], "error": error}));
        }
    }

    /// `ask_machine` from session `index`'s agent: a card of agentd's own,
    /// at risk 3 since the text leaves this machine; it runs only on Send.
    fn ask_machine(&mut self, connection: u64, id: Value, index: usize, args: &Value) {
        let host = args["host"].as_str().unwrap_or("").to_owned();
        let text = args["text"].as_str().unwrap_or("").to_owned();
        if !super::requests::valid_host(&host) {
            self.tool_answer(connection, &id, "host is not a machine as ssh takes it: give HOST or USER@HOST.", true);
            return;
        }
        if text.trim().is_empty() || text.len() > super::requests::MAX_TEXT {
            self.tool_answer(connection, &id, "text is 1 byte to 16 KiB.", true);
            return;
        }
        let request = self.next_request;
        self.next_request += 1;
        let session = self.sessions[index].entry.id.clone();
        let harness = self.sessions[index].entry.harness.clone();
        let generation = self.adapters.get(&harness).map_or(0, |adapter| adapter.generation);
        let tool = wire::Tool { id: format!("ask_machine-{request}"), title: format!("Send a request to {host}"), kind: "fetch".into(), status: ToolStatus::Pending, detail: serde_json::json!({"host": host, "text": text}).to_string(), title_cut: Some(0), detail_cut: Some(0), ..wire::Tool::default() };
        let options = vec![wire::Choice { id: SEND.into(), name: format!("Send to {host}"), kind: "allow_once".into() }, wire::Choice { id: KEEP.into(), name: "Don't send".into(), kind: "reject_once".into() }];
        self.requests.insert(request, Request { harness, generation, id: Value::Null, session: session.clone(), params: Value::Null, revision: 0, unattended: None, machine: Some(Machine { connection, id, host, text }) });
        (self.out)(&FromAgentd::Permission { request, session, tool, options, risk: Some(3), expires: None });
    }

    /// The card of an `ask_machine` call was answered: Send runs ssh off
    /// the event loop ([`Event::Asked`]); anything else sends nothing.
    fn machine_answer(&mut self, machine: Machine, send: bool) {
        let Machine { connection, id, host, text } = machine;
        if !send {
            self.tool_answer(connection, &id, &format!("The user didn't let this go to {host}, so nothing was sent."), true);
            return;
        }
        let asker = self.asker.clone();
        let events = self.events.clone();
        std::thread::spawn(move || {
            let result = asker.ask(&host, &text);
            let _ = events.send(Event::Asked(connection, id, result.map(|answer| super::requests::Answer { text: format!("{host} answered (kept in ~/notes/{}):\n\n{}", answer.note, answer.text), ..answer })));
        });
    }

    fn asked(&mut self, connection: u64, id: Value, result: Result<super::requests::Answer, String>) {
        match result {
            Ok(answer) => self.tool_answer(connection, &id, &answer.text, false),
            Err(why) => self.tool_answer(connection, &id, &why, true),
        }
    }

    /// A request from another machine on socket `connection`: listed in the
    /// Feed, and queued as a run of the job that takes it, or refused.
    fn request(&mut self, connection: u64, from: String, text: String) {
        let scheduler = &self.scheduler;
        let open = self.incoming.iter().filter(|incoming| incoming.connection.is_some() && incoming.request.from.eq_ignore_ascii_case(&from)).count();
        let picked = if text.trim().is_empty() || text.len() > super::requests::MAX_TEXT {
            Err("A request is 1 byte to 16 KiB of text.".to_owned())
        } else if open >= MACHINE_OPEN {
            Err(format!("{MACHINE_OPEN} requests from {from} are waiting or running here already; send this one after they end."))
        } else {
            super::requests::pick(scheduler.jobs(), |job| scheduler.is_approved(&job.hash), &from).map(|job| (job.id.clone(), job.limit))
        };
        let received = now_unix() as i64;
        let mut request = wire::Request { id: new_id(), from: zydra_agent_ui::text::cap(&from, 64).to_owned(), text: zydra_agent_ui::text::cap(&text, super::requests::MAX_TEXT).to_owned(), received, ..wire::Request::default() };
        // Past the most kept, the oldest answered ones go.
        while self.incoming.len() >= MAX_REQUESTS {
            let Some(at) = self.incoming.iter().position(|incoming| incoming.connection.is_none()) else { break };
            self.incoming.remove(at);
        }
        match picked {
            Err(why) => {
                request.state = "refused".into();
                request.summary.clone_from(&why);
                self.incoming.push(Received { request, connection: Some(connection), received: Instant::now(), limit: Duration::ZERO });
                self.end_request(self.incoming.len() - 1, serde_json::json!({"refused": why}));
            }
            Ok((job, limit)) => {
                request.job = Some(job.clone());
                request.state = "queued".into();
                let trigger = serde_json::json!({"trigger": "request", "from": request.from, "request": request.id, "at": received, "job": job});
                (self.out)(&FromAgentd::Request { request: request.clone() });
                self.incoming.push(Received { request, connection: Some(connection), received: Instant::now(), limit: Duration::from_secs(limit) });
                self.queued.push_back((job, trigger));
            }
        }
    }

    /// Request `at` is over: `reply` goes to the asker, whose connection
    /// closes, and the Feed hears its state.
    fn end_request(&mut self, at: usize, reply: Value) {
        if let Some(connection) = self.incoming[at].connection.take() {
            if let Some((mut writer, _)) = self.connections.remove(&connection) {
                let _ = writeln!(writer, "{reply}");
                let _ = writer.shutdown(std::net::Shutdown::Both);
            }
            self.requesting.remove(&connection);
        }
        (self.out)(&FromAgentd::Request { request: self.incoming[at].request.clone() });
    }

    /// Request `at` ended as `state` (`summary`: why, or the answer's first
    /// line) with `answer`.
    fn answer_request(&mut self, at: usize, state: &str, summary: &str, answer: &str) {
        self.incoming[at].request.state = state.to_owned();
        self.incoming[at].request.summary = summary.to_owned();
        self.end_request(at, serde_json::json!({"answer": answer, "state": state, "why": summary}));
    }

    /// Queued requests whose entry left the queue without a run (the job
    /// changed or lost its approval) end as `rejected`.
    fn settle_requests(&mut self) {
        for at in 0..self.incoming.len() {
            let request = &self.incoming[at].request;
            if request.state == "queued" && !self.queued.iter().any(|(_, trigger)| trigger["request"].as_str() == Some(request.id.as_str())) {
                self.answer_request(at, "rejected", "Its job changed or lost its approval before it ran.", "");
            }
        }
    }

    /// The MCP servers session `index` opens with: a job's session only the
    /// slot tools of its `:TOOLS:`, any other the zydra server and the
    /// chosen slots.
    fn servers_for(&self, index: usize, http: bool) -> Value {
        let session = &self.sessions[index];
        match session.job() {
            Some(job) => {
                let tools = self.scheduler.job(job).map(|job| job.tools.clone()).unwrap_or_default();
                Value::Array(job_servers(&self.slots, &tools, http, &self.home))
            }
            None => mcp_servers(self.mcp.as_ref(), &session.token, slot_servers(&self.slots, http, &self.home)),
        }
    }

    fn run_index(&self, run: &str) -> Option<usize> {
        self.runs.iter().rposition(|known| known.id == run)
    }

    /// A run in progress changed state: the Feed tab hears it.
    fn set_run_state(&mut self, run: &str, state: &str) {
        if !self.live.get(run).is_some_and(|live| live.ending.is_none()) {
            return;
        }
        let Some(at) = self.run_index(run) else { return };
        if self.runs[at].state != state {
            self.runs[at].state = state.to_owned();
            self.store.save_runs(&self.runs);
            let run = self.runs[at].clone();
            (self.out)(&FromAgentd::Run { run });
        }
    }

    /// The timer: the jobs are read when it's time, the due ones start.
    fn schedule(&mut self, now: Instant, unix: i64) {
        if self.scheduler.should_scan(now) {
            self.scan(unix);
        }
        self.run_due(unix);
    }

    /// Reads the jobs off the event loop: the answer comes back as
    /// [`Event::Exported`].
    pub(crate) fn scan(&mut self, now: i64) {
        match self.scheduler.request(now) {
            None => self.exported(now, None),
            Some((program, dir, from, to)) => {
                self.scheduler.scanning = true;
                let events = self.events.clone();
                std::thread::spawn(move || {
                    let result = super::jobs::export(&program, &dir, from, to);
                    let _ = events.send(Event::Exported(now, Some(result)));
                });
            }
        }
    }

    fn exported(&mut self, now: i64, result: Option<Result<Vec<Job>, String>>) {
        let applied = self.scheduler.apply(now, result);
        if let Some(text) = applied.error {
            (self.out)(&FromAgentd::Error { session: None, text });
        }
        if applied.changed {
            let jobs = self.scheduler.wire(now);
            (self.out)(&FromAgentd::Jobs { jobs });
        }
        (self.out)(&FromAgentd::NextDue { at: self.scheduler.next_due(now) });
        for message in self.scheduler.to_ask() {
            (self.out)(&message);
        }
        self.withdraw_unapproved(Instant::now());
        self.run_due(now);
    }

    /// The desktop's approved hashes, the whole set.
    fn approvals(&mut self, hashes: Vec<String>) {
        let now = now_unix() as i64;
        let before = self.scheduler.wire(now);
        self.scheduler.set_approved(hashes);
        let jobs = self.scheduler.wire(now);
        if jobs != before {
            (self.out)(&FromAgentd::Jobs { jobs });
        }
        (self.out)(&FromAgentd::NextDue { at: self.scheduler.next_due(now) });
        for message in self.scheduler.to_ask() {
            (self.out)(&message);
        }
        self.withdraw_unapproved(Instant::now());
    }

    /// A job runs only while its current hash is approved: the run of one
    /// that changed, went, or lost its approval is stopped as `rejected`.
    fn withdraw_unapproved(&mut self, now: Instant) {
        let scheduler = &self.scheduler;
        let approved = |job: &str| scheduler.job(job).is_some_and(|job| scheduler.is_approved(&job.hash));
        let withdrawn: Vec<String> = self.live.iter().filter(|(_, live)| live.ending.is_none() && !live.session.is_empty() && !approved(&live.job)).map(|(run, _)| run.clone()).collect();
        self.queued.retain(|(job, _)| approved(job));
        for run in withdrawn {
            self.stop_run(&run, "rejected", now);
        }
    }

    /// Ends run `run` as `ending`: its turn is cancelled and the run ends
    /// when the agent answers, or [`CANCEL_GRACE`] later.
    fn stop_run(&mut self, run: &str, ending: &'static str, now: Instant) {
        let Some(live) = self.live.get_mut(run).filter(|live| live.ending.is_none()) else { return };
        live.ending = Some(ending);
        live.cancelled = Some(now);
        let session = live.session.clone();
        if let Some(index) = self.index_of(&session) {
            self.sessions[index].queue.retain(|prompt| prompt.run.as_deref() != Some(run));
            self.cancel(index);
        }
    }

    /// Starts the jobs due at unix time `now` that are approved, not
    /// running and past their gap; a due job without approval doesn't run
    /// (its card was asked for).
    pub(crate) fn run_due(&mut self, now: i64) {
        for (job, at) in self.scheduler.due(now) {
            let Some(hash) = self.scheduler.job(&job).map(|job| job.hash.clone()) else { continue };
            if !self.scheduler.is_approved(&hash) || self.busy(&job) || !self.scheduler.may_start(&job, now) {
                continue;
            }
            let trigger = serde_json::json!({"trigger": "time", "at": at, "job": job});
            self.queued.push_back((job, trigger));
        }
        self.start_queued();
    }

    /// Job `job` has a run going or waiting, or its session a turn.
    fn busy(&self, job: &str) -> bool {
        self.live.values().any(|live| live.job == job) || self.queued.iter().any(|(queued, _)| queued == job) || self.sessions.iter().any(|session| session.job() == Some(job) && (session.turn.is_some() || !session.queue.is_empty()))
    }

    /// The Feed tab's Run now.
    fn run_now(&mut self, job: &str) {
        let Some(hash) = self.scheduler.job(job).map(|job| job.hash.clone()) else {
            (self.out)(&FromAgentd::Error { session: None, text: "That job isn't in ~/notes any more.".into() });
            return;
        };
        if !self.scheduler.is_approved(&hash) {
            for message in self.scheduler.ask_again(job) {
                (self.out)(&message);
            }
            (self.out)(&FromAgentd::Error { session: None, text: "Approve the job first: its card is at the top of the Feed tab.".into() });
            return;
        }
        if self.busy(job) {
            (self.out)(&FromAgentd::Error { session: None, text: "That job is running now, and a job never runs twice at once.".into() });
            return;
        }
        let trigger = serde_json::json!({"trigger": "manual", "at": now_unix(), "job": job});
        self.queued.push_back((job.to_owned(), trigger));
        self.start_queued();
    }

    /// Starts queued jobs while fewer than [`MAX_RUNS`] run. A due time
    /// whose job is busy is dropped; a request waits for the job's turn.
    fn start_queued(&mut self) {
        let mut held = Vec::new();
        while self.live.len() < MAX_RUNS {
            let Some((id, trigger)) = self.queued.pop_front() else { break };
            let Some(job) = self.scheduler.job(&id).filter(|job| self.scheduler.is_approved(&job.hash)).cloned() else { continue };
            if self.sessions.iter().any(|session| session.job() == Some(&id) && (session.turn.is_some() || !session.queue.is_empty())) {
                if trigger["trigger"] == "request" {
                    held.push((id, trigger));
                }
                continue;
            }
            self.start_run(&job, &trigger);
        }
        for entry in held.into_iter().rev() {
            self.queued.push_front(entry);
        }
    }

    /// A run of `job`: a turn of the job's session (made on its first run),
    /// with the job's body after the framing line, the trigger as data.
    fn start_run(&mut self, job: &Job, trigger: &Value) {
        let harness = match job.agent.as_deref() {
            Some("model") => self.model_harness().map(str::to_owned).ok_or_else(|| "The job runs on the Model slot, and no model is chosen or running.".to_owned()),
            Some(harness) if self.spawner.known(harness) => Ok(harness.to_owned()),
            Some(other) => Err(format!("The job names the agent {other}, which Zydra doesn't know: use claude, codex or model.")),
            None => Ok(self.plan.clone().unwrap_or_else(|| self.harness.clone())),
        }
        // Nobody watches a run, and Hermes doesn't ask for all it runs.
        .and_then(|harness| if harness == "hermes" { Err(NO_HERMES_JOBS.to_owned()) } else { Ok(harness) });
        let started = now_unix() as i64;
        let mut live = Live { job: job.id.clone(), session: String::new(), title: job.title.clone(), tags: job.tags.clone(), harness: harness.clone().unwrap_or_default(), started, deadline: Instant::now() + Duration::from_secs(job.limit), ending: None, cancelled: None, text: String::new(), last: String::new(), log: Vec::new(), why: None };
        let mut run = Run { id: new_id(), job: job.id.clone(), session: String::new(), started, state: "running".into(), note: None, summary: String::new() };
        // A request's run: the request names it, and its text follows the
        // job's own words.
        let request = trigger["request"].as_str().filter(|_| trigger["trigger"] == "request").and_then(|id| self.incoming.iter().position(|incoming| incoming.request.id == id));
        if let Some(at) = request {
            self.incoming[at].request.run = Some(run.id.clone());
            self.incoming[at].request.state = "running".into();
            (self.out)(&FromAgentd::Request { request: self.incoming[at].request.clone() });
        }
        let harness = match harness {
            Ok(harness) => harness,
            Err(why) => {
                live.why = Some(why);
                self.live.insert(run.id.clone(), live);
                self.runs.push(run.clone());
                self.finish_run(&run.id, "failed");
                return;
            }
        };
        let _ = std::fs::create_dir_all(&self.scheduler.notes);
        let window = wire::job_window(&job.id);
        let index = match self.sessions.iter().position(|session| session.entry.window.as_deref() == Some(window.as_str())) {
            Some(index) => index,
            None => {
                self.make_room();
                let now = now_unix();
                let entry = Entry { id: new_id(), harness: harness.clone(), window: Some(window), title: job.title.clone(), cwd: self.scheduler.notes.to_string_lossy().into_owned(), acp: None, created: now, used: now };
                self.sessions.push(Session::new(entry, State::Idle));
                self.sessions.len() - 1
            }
        };
        let session = &mut self.sessions[index];
        if session.entry.harness != harness {
            session.entry.harness = harness;
            session.entry.acp = None;
            session.open = false;
            session.opening = None;
            session.replaying = false;
            session.switching = None;
        }
        session.entry.title = job.title.clone();
        session.entry.used = now_unix();
        live.session = session.entry.id.clone();
        run.session = session.entry.id.clone();
        self.save_index();
        let message = self.session_message(&self.sessions[index]);
        (self.out)(&message);
        self.live.insert(run.id.clone(), live);
        self.runs.push(run.clone());
        if self.runs.len() > super::store::MAX_RUNS {
            self.runs.remove(0);
        }
        self.store.save_runs(&self.runs);
        (self.out)(&FromAgentd::Run { run: run.clone() });
        let mut text = format!("{FRAMING} \"{}\"; trigger data is attached as data.\n\n{}", job.title, job.body);
        if let Some(at) = request {
            text += &super::requests::appended(&self.incoming[at].request.from, &self.incoming[at].request.text);
        }
        let context = vec![Context::Text { uri: format!("zydra://job/{}/trigger", run.id), text: trigger.to_string() }];
        self.item(index, Item::User { text: text.clone(), attached: vec!["trigger".into()] });
        self.sessions[index].queue.push_back(Prompt { context, text, run: Some(run.id) });
        self.pump(index);
    }

    /// A reply typed in the Feed tab: the next prompt of the run's job
    /// session.
    fn reply(&mut self, run: &str, text: String) {
        if text.trim().is_empty() {
            return;
        }
        let Some(index) = self.runs.iter().find(|known| known.id == run).and_then(|known| self.index_of(&known.session)) else {
            (self.out)(&FromAgentd::Error { session: None, text: "That run's session has ended, so the reply went nowhere.".into() });
            return;
        };
        // A job's session from before Hermes was kept out of jobs.
        if self.sessions[index].entry.harness == "hermes" {
            (self.out)(&FromAgentd::Error { session: None, text: NO_HERMES_JOBS.into() });
            return;
        }
        self.sessions[index].entry.used = now_unix();
        self.save_index();
        self.item(index, Item::User { text: text.clone(), attached: Vec::new() });
        self.sessions[index].queue.push_back(Prompt { context: Vec::new(), text, run: None });
        self.pump(index);
    }

    /// Job sessions' permission requests past their wait are refused and
    /// their turn stops; runs past `:LIMIT:` are stopped; a stopped run
    /// whose agent doesn't end its turn is ended.
    fn check_runs(&mut self, now: Instant) {
        // A request that waited for a free run past its job's limit ends.
        for at in 0..self.incoming.len() {
            let incoming = &self.incoming[at];
            if incoming.request.state == "queued" && now.duration_since(incoming.received) >= incoming.limit {
                let id = incoming.request.id.clone();
                self.queued.retain(|(_, trigger)| trigger["request"].as_str() != Some(id.as_str()));
                self.answer_request(at, "limit", "It waited for a free run past its job's time limit.", "");
            }
        }
        let expired: Vec<u64> = self.requests.iter().filter(|(_, request)| request.unattended.as_ref().is_some_and(|unattended| now.duration_since(unattended.asked) >= unattended.wait)).map(|(id, _)| *id).collect();
        for request in expired {
            let Some(asked) = self.requests.get(&request) else { continue };
            let session = asked.session.clone();
            let reject = asked.unattended.as_ref().and_then(|unattended| unattended.reject.clone());
            self.answer(request, reject.as_deref());
            (self.out)(&FromAgentd::PermissionGone { request });
            if let Some(index) = self.index_of(&session) {
                self.item(index, Item::Note { text: "Nobody answered the permission request in time, so Zydra refused it and stopped the turn.".into() });
                match self.sessions[index].run.clone() {
                    Some(run) => self.stop_run(&run, "rejected", now),
                    None => self.cancel(index),
                }
            }
        }
        let over: Vec<String> = self.live.iter().filter(|(_, live)| live.ending.is_none() && !live.session.is_empty() && now >= live.deadline).map(|(run, _)| run.clone()).collect();
        for run in over {
            self.stop_run(&run, "limit", now);
        }
        let stuck: Vec<(String, String)> = self.live.iter().filter(|(_, live)| live.cancelled.is_some_and(|at| now.duration_since(at) >= CANCEL_GRACE)).map(|(run, live)| (run.clone(), live.session.clone())).collect();
        for (run, session) in stuck {
            if let Some(index) = self.index_of(&session)
                && self.sessions[index].run.as_deref() == Some(run.as_str())
            {
                self.fail_session(index, "The agent didn't stop its turn when asked, so Zydra ended it.");
            }
        }
    }

    /// Runs whose prompt is neither queued nor running any more (the
    /// adapter failed, the session closed) end.
    fn settle_runs(&mut self) {
        let gone: Vec<String> = self
            .live
            .iter()
            .filter(|(run, live)| {
                self.index_of(&live.session).is_none_or(|index| {
                    let session = &self.sessions[index];
                    let running = session.turn.is_some() && session.run.as_deref() == Some(run.as_str());
                    !running && !session.queue.iter().any(|prompt| prompt.run.as_deref() == Some(run.as_str()))
                })
            })
            .map(|(run, _)| run.clone())
            .collect();
        for run in gone {
            let session = self.live.get(&run).map(|live| live.session.clone()).unwrap_or_default();
            if let Some(index) = self.index_of(&session)
                && self.sessions[index].run.as_deref() == Some(run.as_str())
            {
                self.sessions[index].run = None;
            }
            let ending = self.live.get(&run).and_then(|live| live.ending);
            self.finish_run(&run, ending.unwrap_or("failed"));
        }
    }

    /// Run `run` ended as `state`: the Feed tab hears it, and its note is
    /// written off the event loop ([`Event::Fed`]).
    fn finish_run(&mut self, run: &str, state: &str) {
        let Some(live) = self.live.remove(run) else { return };
        let ended = now_unix() as i64;
        let answer = if live.last.trim().is_empty() { live.text } else { live.last };
        let summary = live.why.unwrap_or_else(|| super::feed::summary(&answer, state));
        let Some(at) = self.run_index(run) else { return };
        self.runs[at].state = state.to_owned();
        self.runs[at].summary = summary;
        self.store.save_runs(&self.runs);
        (self.out)(&FromAgentd::Run { run: self.runs[at].clone() });
        if let Some(request) = self.incoming.iter().position(|incoming| incoming.request.run.as_deref() == Some(run)) {
            let summary = self.runs[at].summary.clone();
            self.answer_request(request, state, &summary, &answer);
        }
        let log: Vec<String> = live.log.iter().map(|(_, status, title, kind)| format!("{} {title} ({kind})", zydra_agent_ui::chat::status_mark(*status))).collect();
        let notes = super::notes::Notes::new(self.scheduler.notes.clone());
        let agent = if live.harness.is_empty() { "none".to_owned() } else { self.spawner.label(&live.harness) };
        let (id, state, session, events) = (run.to_owned(), state.to_owned(), live.session, self.events.clone());
        let (job, title, tags, started) = (live.job, live.title, live.tags, live.started);
        std::thread::spawn(move || {
            let note = super::feed::Ended { job: &job, title: &title, tags: &tags, agent: &agent, state: &state, session: &session, started, ended, answer: &answer, log: &log };
            let result = super::feed::write(&notes, &note);
            let _ = events.send(Event::Fed(id, result));
        });
    }

    /// Run `run`'s note was written, or wasn't.
    fn fed(&mut self, run: &str, result: Result<String, String>) {
        let Some(at) = self.run_index(run) else { return };
        match result {
            Ok(file) => {
                self.runs[at].note = Some(file);
                self.store.save_runs(&self.runs);
                (self.out)(&FromAgentd::Run { run: self.runs[at].clone() });
            }
            Err(why) => (self.out)(&FromAgentd::Error { session: None, text: format!("The feed note of a run was not written: {why}") }),
        }
    }

    /// agentd is ending: every adapter is asked to end. Whether one of them is being killed ([`Event::StopWaited`]).
    pub fn stop_all(&mut self) -> bool {
        for session in &mut self.sessions {
            if let Some(held) = session.unsaved.take() {
                self.store.append(&session.entry.id, &held);
            }
        }
        let mut killing = false;
        for adapter in self.adapters.values_mut() {
            killing |= adapter.live && adapter.stopped_for.is_some();
            adapter.stopping = true;
            if let Some(stop) = adapter.stop.as_mut() {
                stop();
            }
        }
        killing
    }
}

#[cfg(test)]
mod tests;
