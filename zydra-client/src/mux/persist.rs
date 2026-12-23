// SPDX-License-Identifier: AGPL-3.0-only
//! Where the local desktop keeps its state, and the saved session: the
//! state directory `$XDG_STATE_HOME/zydra` (macOS: `~/Library/Application
//! Support/zydra`) holds `local-server.log` and one `NAME.json` per session
//! (`local.json` for plain `zydra`, `work.json` for `zydra -s work`): the
//! plane, the floats, the layout mode, and each window's title, folder and
//! what it ran (a shell, a known agent, a launcher command, terminal-browser
//! at its page, tode, a GUI app). With "Keep terminal text" on,
//! `NAME.scrollback.json` beside it holds each terminal's last lines.
//!
//! The server saves at most every 2 s after a change, looks every 5 s for
//! changes no event reports (a `cd` without OSC 7, an agent started in a
//! shell, a page terminal-browser went to), and saves when it quits; a
//! save that would write the same bytes writes nothing. On start it
//! reopens each window ([`reopen`]) and says what came back ([`Summary`]).
//! A file it cannot read is renamed `NAME.json.bad`; one a newer zydra
//! wrote is kept whole as `NAME.json.vN`; either way the server starts
//! fresh and says so.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zydra_layout::Plane;
use zydra_layout::cosmoja::{Floats, LayoutMode};

use super::desktop::RowMeta;
use crate::settings::{AppUse, Field, Settings};

/// The saved file's format. 2 added each window's `kind` and what it ran;
/// a version 1 file reads as shells.
const VERSION: u32 = 2;
const OLDEST: u32 = 1;

/// A terminal's kept text: its last lines, at most this many bytes.
pub const TEXT_LINES: usize = 1000;
pub const TEXT_BYTES: usize = 256 << 10;

/// Coding agents that reopen their last session in a folder: the name, the
/// line that does it (the guest's `agent_resume_line`,
/// `backend/src/model.rs`), and the path their npm package runs from.
const AGENTS: &[(&str, &str, &str)] = &[("claude", "claude --continue", "/@anthropic-ai/claude-code/"), ("codex", "codex resume --last", "/@openai/codex/")];
/// Interpreters an agent's script runs under (`node cli.js`).
const INTERPRETERS: &[&str] = &["node", "bun", "deno"];

/// The line that reopens `program`'s last session, if it is a known agent.
pub fn resume_line(program: &str) -> Option<&'static str> {
    AGENTS.iter().find(|(name, ..)| *name == program).map(|(_, line, _)| *line)
}

/// The known agent a process is, from its `comm` and first two arguments
/// (the guest's `activity::agent`, for the two that resume).
pub fn agent_named(comm: &str, argv: &[&str]) -> Option<&'static str> {
    let base = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
    let script = argv.get(1).filter(|_| argv.first().is_some_and(|first| INTERPRETERS.contains(&base(first).as_str())));
    AGENTS
        .iter()
        .find(|(name, _, package)| comm == *name || argv.first().is_some_and(|first| base(first) == *name) || script.is_some_and(|script| base(script) == *name || script.contains(package)))
        .map(|(name, ..)| *name)
}

/// The known agent process `pid` runs.
fn agent_of(pid: u32) -> Option<&'static str> {
    let argv = super::process::argv(pid).unwrap_or_default();
    let argv: Vec<&str> = argv.iter().take(3).map(String::as_str).collect();
    agent_named(&super::process::name(pid)?, &argv)
}

/// The known agent in a terminal's foreground: its process group's leader,
/// or for a `sh -c LINE` leader (a restored agent's window runs `claude
/// --continue; exec $SHELL`) one of its children.
pub fn foreground_agent(leader: u32) -> Option<&'static str> {
    if let Some(agent) = agent_of(leader) {
        return Some(agent);
    }
    if !super::process::argv(leader)?.iter().skip(1).any(|arg| arg == "-c") {
        return None;
    }
    super::process::children(leader).into_iter().take(16).find_map(agent_of)
}

/// Whether process `leader` (a terminal's foreground) is terminal-browser:
/// its launcher, or its Electron or Node running the package (on NixOS
/// maybe through `zydra compat-run`).
pub fn foreground_browser(leader: u32) -> bool {
    let Some(argv) = super::process::argv(leader) else { return false };
    let argv: Vec<&str> = argv.iter().take(3).map(String::as_str).collect();
    runs_browser(&argv)
}

fn runs_browser(argv: &[&str]) -> bool {
    let Some(first) = argv.first() else { return false };
    let runner = matches!(first.rsplit('/').next(), Some("electron" | "node" | "bash" | "sh" | "zydra"));
    std::iter::once(first).chain(argv[1..].iter().filter(|_| runner)).any(|arg| {
        let mut parts: Vec<&str> = arg.split('/').collect();
        let base = parts.pop().unwrap_or_default();
        // The program itself, or a file inside its package's directory.
        base == "terminal-browser" || parts.iter().any(|part| part.starts_with("terminal-browser-") || part.contains("-terminal-browser-"))
    })
}

/// The local desktop's state directory.
pub fn state_dir() -> PathBuf {
    if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(state).join("zydra");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support").join("zydra")
    } else {
        home.join(".local").join("state").join("zydra")
    }
}

/// The server's log, beside the saved layout.
pub fn log_path() -> PathBuf {
    state_dir().join("local-server.log")
}

/// The saved session of the session whose socket is `socket`: `NAME.json`
/// for `NAME.sock`, so two sessions never restore or overwrite each
/// other's.
pub fn path(socket: &Path) -> PathBuf {
    let name = socket.file_stem().and_then(|stem| stem.to_str()).unwrap_or("local");
    state_dir().join(format!("{name}.json"))
}

/// The kept terminal text beside a saved session: `NAME.scrollback.json`.
pub fn text_path(saved: &Path) -> PathBuf {
    saved.with_extension("scrollback.json")
}

/// What a window ran, for its restore.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The user's shell (a known agent in it is `agent`).
    #[default]
    Shell,
    /// A command the launcher ran (`command`): htop, a terminal web browser
    /// at the address it was opened at.
    Command,
    /// terminal-browser hosted in the window, at `url`.
    Browser,
    /// tode hosted in the window, in its folder.
    Code,
    /// A GUI app in a tile: `name`, and `command` its desktop entry's line.
    App,
    /// A window nothing can open again: a window of the user's own screen,
    /// a GUI app's second window.
    Other,
}

/// One window as saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWindow {
    /// Its handle in `rows`; a restored window keeps it.
    pub handle: u32,
    #[serde(default)]
    pub title: String,
    /// Its folder: the one its shell last reported (OSC 7), else its
    /// foreground process's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The known coding agent in its foreground, resumed only when "Reopen
    /// my commands" is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default)]
    pub kind: Kind,
    /// What a `Command` or an `App` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// An `App`'s name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The page a `Browser` showed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl SavedWindow {
    pub fn shell(handle: u32, title: String, cwd: Option<String>) -> Self {
        Self { handle, title, cwd, agent: None, kind: Kind::Shell, command: None, name: None, url: None }
    }
}

/// Everything a session's `NAME.json` holds. The plane's `rows`, `active_row` and
/// `focused` sit at the top level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub version: u32,
    #[serde(flatten)]
    pub plane: Plane<u32, RowMeta>,
    #[serde(default)]
    pub layout: LayoutMode,
    #[serde(default)]
    pub floats: Floats<u32>,
    pub windows: Vec<SavedWindow>,
    /// The desktop's epoch (`agent::window_key`): its agent sessions and
    /// their "Always" grants name windows by handle and epoch, so a
    /// restored window finds them again. An older record has none: its
    /// restore starts a new epoch.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub epoch: String,
}

impl Saved {
    pub fn new(plane: Plane<u32, RowMeta>, layout: LayoutMode, floats: Floats<u32>, windows: Vec<SavedWindow>) -> Self {
        Self { version: VERSION, plane, layout, floats, windows, epoch: String::new() }
    }

    /// Whether the plane keeps its invariants and no window is saved twice.
    /// A window the plane names without a record (a tile an older version
    /// did not save) loses its place at restore; a record the plane does
    /// not name is not opened.
    fn readable(&self) -> bool {
        let mut saved: Vec<u32> = self.windows.iter().map(|window| window.handle).collect();
        saved.sort_unstable();
        (OLDEST..=VERSION).contains(&self.version) && self.plane.is_valid() && !saved.windows(2).any(|pair| pair[0] == pair[1])
    }
}

/// What a session's file held at start.
#[derive(Debug, PartialEq)]
pub enum Loaded {
    /// No file (a first start, or the last window closed by hand).
    Nothing,
    Saved(Saved),
    /// It did not read; it is at `aside` now.
    Broken { aside: PathBuf },
    /// A newer zydra wrote it (format `version`); it is kept whole at
    /// `aside`, so going back to that version finds it there.
    Newer { version: u32, aside: PathBuf },
}

/// The saved session. A file that does not read is renamed
/// `NAME.json.bad`; one a newer version wrote, `NAME.json.vN`.
pub fn load(path: &Path) -> Loaded {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Loaded::Nothing,
        Err(error) => {
            eprintln!("zydra --local-server: cannot read {}: {error}", path.display());
            return Loaded::Nothing;
        }
    };
    #[derive(Deserialize)]
    struct Head {
        version: u32,
    }
    if let Ok(Head { version }) = serde_json::from_str::<Head>(&text)
        && version > VERSION
    {
        let aside = path.with_extension(format!("json.v{version}"));
        eprintln!("zydra --local-server: {} is from a newer zydra (format {version}); kept as {}", path.display(), aside.display());
        let _ = fs::rename(path, &aside);
        return Loaded::Newer { version, aside };
    }
    match serde_json::from_str::<Saved>(&text) {
        Ok(mut saved) if saved.readable() => {
            saved.version = VERSION;
            Loaded::Saved(saved)
        }
        _ => {
            let aside = path.with_extension("json.bad");
            eprintln!("zydra --local-server: {} is not a session this version reads; moved to {}", path.display(), aside.display());
            let _ = fs::rename(path, &aside);
            Loaded::Broken { aside }
        }
    }
}

/// How a saved window opens again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reopen {
    /// The user's shell, typing a known agent's resume line first.
    Shell { resume: Option<&'static str> },
    /// A command line, run as the launcher runs it; `embed` for a pixel app
    /// the window hosts (terminal-browser, tode).
    Command { line: String, name: String, embed: bool },
    /// A GUI app in a tile.
    App { name: String, command: String },
    /// Nothing opens; why.
    No(&'static str),
}

/// How `window` opens again: shells always; a known agent resumed and a
/// launcher command run again when `commands` ("Reopen my commands"), else
/// a shell in their folder; terminal-browser at its page and tode in its
/// folder; a GUI app when GUI apps in tiles are on (`gui`).
pub fn reopen(window: &SavedWindow, commands: bool, gui: bool) -> Reopen {
    match window.kind {
        Kind::Shell => Reopen::Shell { resume: window.agent.as_deref().and_then(resume_line).filter(|_| commands) },
        Kind::Command => match window.command.as_deref().filter(|line| commands && runnable(line)) {
            Some(line) => Reopen::Command { line: line.to_owned(), name: super::ui::program_name(line).to_owned(), embed: false },
            None => Reopen::Shell { resume: None },
        },
        Kind::Browser => {
            let line = match window.url.as_deref().filter(|url| page(url)) {
                Some(url) => format!("terminal-browser {}", shell_quote(url)),
                None => "terminal-browser".to_owned(),
            };
            Reopen::Command { line, name: "terminal-browser".into(), embed: true }
        }
        Kind::Code => Reopen::Command { line: "tode".into(), name: "tode".into(), embed: true },
        Kind::App => match (window.name.as_deref(), window.command.as_deref().filter(|line| runnable(line))) {
            (Some(name), Some(command)) if gui => Reopen::App { name: name.to_owned(), command: command.to_owned() },
            (Some(_), Some(_)) => Reopen::No("GUI apps in tiles are off"),
            _ => Reopen::No("nothing to run"),
        },
        Kind::Other => Reopen::No("it was not started here"),
    }
}

/// A command line fit to run again: one line, of a sane length.
fn runnable(line: &str) -> bool {
    !line.trim().is_empty() && line.len() <= 4096 && !line.chars().any(char::is_control)
}

/// A page terminal-browser may open again: http, https or file, one line.
fn page(url: &str) -> bool {
    url.len() <= 4096 && !url.chars().any(char::is_control) && ["http://", "https://", "file://"].iter().any(|scheme| url.starts_with(scheme))
}

fn shell_quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|char| char.is_ascii_alphanumeric() || "-_./:=@%+,".contains(char)) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// What a restore did, for its notice and the log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The desktop restarted for an update of zydra, not after a reboot.
    pub updated: bool,
    /// "Keep terminal text" is on.
    pub text_kept: bool,
    /// Windows that came back, and the workspaces they are in.
    pub back: usize,
    pub workspaces: usize,
    /// Agents resumed: their resume lines.
    pub resumed: Vec<String>,
    /// Commands, pages and apps opened again.
    pub reopened: Vec<String>,
    /// Agents and commands that came back as a shell in their folder
    /// because "Reopen my commands" is off.
    pub as_shells: Vec<String>,
    /// Windows that did not come back, and why.
    pub lost: Vec<(String, String)>,
    /// Folders that are gone: their windows opened in the home.
    pub gone_folders: Vec<String>,
}

impl Summary {
    /// The notice's title and body. The body leads with what a toast's two
    /// lines show: the count, then what did not come back.
    pub fn notice(&self) -> (String, String) {
        let plural = |count: usize, one: &str| if count == 1 { format!("1 {one}") } else { format!("{count} {one}s") };
        let list = |items: &[String]| {
            let shown: Vec<&str> = items.iter().take(3).map(String::as_str).collect();
            let more = items.len().saturating_sub(3);
            if more > 0 { format!("{} and {more} more", shown.join(", ")) } else { shown.join(", ") }
        };
        let mut body = format!("{} in {} came back.", plural(self.back, "window"), plural(self.workspaces, "workspace"));
        if self.updated {
            // A toast shows two lines of 44 cells: these fill them.
            let whole = self.lost.is_empty() && self.gone_folders.is_empty();
            match (whole, self.text_kept) {
                (true, true) => body = "Windows and folders are back.".into(),
                (true, false) => body = "Windows and folders are back, earlier text isn't. Keep terminal text: Alt+M, Settings.".into(),
                (false, true) => {}
                (false, false) => body.push_str(" Earlier text didn't. Keep terminal text: Alt+M, Settings."),
            }
        }
        if !self.lost.is_empty() {
            let lost: Vec<String> = self.lost.iter().map(|(what, why)| format!("{what} ({why})")).collect();
            body.push_str(&format!(" Not back: {}.", list(&lost)));
        }
        if !self.resumed.is_empty() {
            body.push_str(&format!(" Resumed: {}.", list(&self.resumed)));
        }
        if !self.reopened.is_empty() {
            body.push_str(&format!(" Reopened: {}.", list(&self.reopened)));
        }
        if !self.as_shells.is_empty() {
            body.push_str(&format!(" As shells, Reopen my commands is off: {}.", list(&self.as_shells)));
        }
        if !self.gone_folders.is_empty() {
            body.push_str(&format!(" Gone, opened in your home: {}.", list(&self.gone_folders)));
        }
        let title = if self.updated { UPDATED } else { "Restored after a restart" };
        (title.into(), body)
    }
}

/// The title after a restart for an update of zydra.
const UPDATED: &str = "Zydra was updated and restarted";

/// The notice for a file that did not come back, if any; `updated` as
/// [`Summary::updated`].
pub fn unrestored(loaded: &Loaded, updated: bool) -> Option<(String, String)> {
    let name = |aside: &Path| aside.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let body = match loaded {
        Loaded::Broken { aside } => format!("The saved session did not read; it is {} now. This desktop started fresh.", name(aside)),
        Loaded::Newer { version, aside } => format!("A newer zydra saved it (format {version}); it is kept as {}. This desktop started fresh.", name(aside)),
        Loaded::Nothing if updated => return Some((UPDATED.into(), "No saved windows were found.".into())),
        Loaded::Nothing | Loaded::Saved(_) => return None,
    };
    Some(("Not restored after a restart".into(), body))
}

/// The colours of the terminal attached last (`local-colors.json`): the
/// desktop starts in them, so a program a restart reopens before any
/// terminal attaches (`claude --continue`, whose "Auto" theme asks OSC 11
/// at once) hears the user's background, not the default dark one.
fn colors_path() -> PathBuf {
    state_dir().join("local-colors.json")
}

pub fn load_colors() -> Option<zydra_proto::control::TerminalColors> {
    serde_json::from_slice(&fs::read(colors_path()).ok()?).ok()
}

/// Keeps `colors` for the next start, off the event loop.
pub fn save_colors(colors: zydra_proto::control::TerminalColors) {
    thread::spawn(move || {
        let path = colors_path();
        let Ok(text) = serde_json::to_vec(&colors) else { return };
        let _ = fs::create_dir_all(state_dir());
        let temporary = path.with_extension("json.new");
        if OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary).and_then(|mut file| file.write_all(&text)).is_ok() {
            let _ = fs::rename(&temporary, &path);
        }
    });
}

/// Writes the session atomically, mode 0600 (the saver writes through
/// `Written`, which skips bytes it already wrote).
#[cfg(test)]
pub fn save(path: &Path, saved: &Saved) -> io::Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(saved).map_err(io::Error::other)?)
}

/// `bytes` at `path` through a temporary file, synced, mode 0600.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let temporary = PathBuf::from(temporary);
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// `NAME.scrollback.json`: each window's kept text by handle.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Texts {
    pub version: u32,
    pub windows: BTreeMap<u32, String>,
}

/// The kept text of a session, empty when none or unreadable.
pub fn load_texts(saved: &Path) -> BTreeMap<u32, String> {
    let Ok(bytes) = fs::read(text_path(saved)) else { return BTreeMap::new() };
    match serde_json::from_slice::<Texts>(&bytes) {
        Ok(texts) if texts.version == 1 => texts.windows,
        _ => BTreeMap::new(),
    }
}

/// Removes a session's saved files: restore turned off, or the last window
/// closed by hand.
pub fn remove(saved: &Path) {
    let _ = fs::remove_file(saved);
    let _ = fs::remove_file(text_path(saved));
}

/// What goes with a session's save besides `Saved`.
#[derive(Debug, Default)]
pub struct Extras {
    /// terminal-browser windows and their PTYs: the saver asks each
    /// browser for its page ([`browser_pages`]).
    pub browsers: Vec<(u32, PathBuf)>,
    /// Each terminal's kept text; None keeps none (and removes the file).
    pub texts: Option<BTreeMap<u32, String>>,
}

/// What the saver writes.
enum Job {
    Layout(PathBuf, Box<Saved>, Extras),
    Remove(PathBuf),
    /// The settings, of which only these fields changed.
    Settings(Box<Settings>, Vec<Field>),
    AppUse(BTreeMap<String, AppUse>),
}

/// Writes `NAME.json`, its kept text, `config.toml` and the launcher's
/// counts on a thread of its own, in the order asked, only the newest of
/// each kind when several wait (the changed fields of every settings job):
/// the `fsync` took seconds under heavy disk load, and on the event loop it
/// froze the desktop that long. A session's bytes that match its last write
/// are not written again.
pub struct Saver {
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    /// Settings jobs sent and not written yet.
    pending: Arc<AtomicUsize>,
}

impl Saver {
    /// A saver whose settings go to `config` (`config.toml`; None: no
    /// home, so nowhere). `unsaved` hears why the usage report's switch
    /// could not be written: that one is not left to the log.
    pub fn new(config: Option<PathBuf>, unsaved: impl Fn(String) + Send + 'static) -> Self {
        let (jobs, inbox) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&pending);
        let thread = thread::spawn(move || write_jobs(&inbox, config.as_deref(), &counter, &unsaved));
        Self { jobs: Some(jobs), thread: Some(thread), pending }
    }

    pub fn layout_with(&self, path: PathBuf, saved: Saved, extras: Extras) {
        self.send(Job::Layout(path, Box::new(saved), extras));
    }

    /// Removes the session's files after what was asked before.
    pub fn remove(&self, path: PathBuf) {
        self.send(Job::Remove(path));
    }

    /// Writes `fields` of `settings` into the file as it is then.
    pub fn settings(&self, settings: Settings, fields: Vec<Field>) {
        if self.jobs.is_some() {
            self.pending.fetch_add(1, Ordering::SeqCst);
        }
        self.send(Job::Settings(Box::new(settings), fields));
    }

    pub fn app_use(&self, uses: BTreeMap<String, AppUse>) {
        self.send(Job::AppUse(uses));
    }

    /// Whether a settings change is still on its way to the file.
    pub fn settings_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// Waits until everything asked for is written.
    pub fn finish(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The saver thread's memory: the bytes last written to each file, and
/// each browser window's last known page.
#[derive(Default)]
struct Written {
    files: BTreeMap<PathBuf, Vec<u8>>,
    pages: BTreeMap<u32, String>,
}

impl Written {
    fn write(&mut self, path: &Path, bytes: Vec<u8>) {
        if self.files.get(path) == Some(&bytes) && path.exists() {
            return;
        }
        match write_atomic(path, &bytes) {
            Ok(()) => {
                self.files.insert(path.to_path_buf(), bytes);
            }
            Err(error) => eprintln!("zydra --local-server: cannot save {}: {error}", path.display()),
        }
    }

    fn remove(&mut self, path: &Path) {
        let text = text_path(path);
        self.files.remove(path);
        self.files.remove(&text);
        remove(path);
    }

    fn layout(&mut self, path: &Path, mut saved: Saved, extras: Extras) {
        if !extras.browsers.is_empty() {
            let pages = browser_pages();
            for (handle, tty) in &extras.browsers {
                if let Some(url) = pages.get(tty) {
                    self.pages.insert(*handle, url.clone());
                }
            }
        }
        for window in &mut saved.windows {
            if window.kind == Kind::Browser
                && let Some(url) = self.pages.get(&window.handle)
            {
                window.url = Some(url.clone());
            }
        }
        self.pages.retain(|handle, _| saved.windows.iter().any(|window| window.handle == *handle));
        match serde_json::to_vec_pretty(&saved) {
            Ok(bytes) => self.write(path, bytes),
            Err(error) => eprintln!("zydra --local-server: cannot save the layout: {error}"),
        }
        let text = text_path(path);
        match extras.texts {
            Some(windows) => match serde_json::to_vec(&Texts { version: 1, windows }) {
                Ok(bytes) => self.write(&text, bytes),
                Err(error) => eprintln!("zydra --local-server: cannot save the terminal text: {error}"),
            },
            None => {
                if self.files.remove(&text).is_some() || text.exists() {
                    let _ = fs::remove_file(&text);
                }
            }
        }
    }
}

fn write_jobs(inbox: &Receiver<Job>, config: Option<&Path>, pending: &AtomicUsize, unsaved: &dyn Fn(String)) {
    let mut written = Written::default();
    while let Ok(first) = inbox.recv() {
        // The newest of each kind, in the order the layout jobs came: a
        // removal after a save wins, a save after a removal writes again.
        let (mut layout, mut settings, mut app_use) = (None, None, None);
        let mut fields: Vec<Field> = Vec::new();
        let mut settings_jobs = 0;
        for job in std::iter::once(first).chain(inbox.try_iter()) {
            match job {
                Job::Layout(..) | Job::Remove(_) => layout = Some(job),
                Job::Settings(newer, changed) => {
                    settings = Some(newer);
                    fields.extend(changed);
                    settings_jobs += 1;
                }
                Job::AppUse(uses) => app_use = Some(uses),
            }
        }
        fields.sort_unstable();
        fields.dedup();
        let failed = settings.zip(config).and_then(|(settings, path)| crate::settings::save(path, &settings, &fields).err());
        pending.fetch_sub(settings_jobs, Ordering::SeqCst);
        if let Some(error) = failed {
            eprintln!("zydra --local-server: cannot save the settings: {error}");
            if fields.contains(&Field::Telemetry) {
                unsaved(error.to_string());
            }
        }
        if let (Some(uses), Some(dir)) = (app_use, config.and_then(Path::parent))
            && let Err(error) = crate::settings::save_app_use(dir, &uses)
        {
            eprintln!("zydra --local-server: cannot save the launcher's counts: {error}");
        }
        match layout {
            Some(Job::Layout(path, saved, extras)) => written.layout(&path, *saved, extras),
            Some(Job::Remove(path)) => written.remove(&path),
            _ => {}
        }
    }
}

/// How long the saver waits on one terminal-browser's answer.
const BROWSER_WAIT: Duration = Duration::from_millis(300);

/// The page each running terminal-browser shows, by the terminal it runs
/// in: every instance listens on `instances/KEY.sock` in its runtime
/// directory ([`browser_runtime`]) and answers
/// `{"id":"zydra","cmd":"state"}` with its `tty` and `url`.
pub fn browser_pages() -> BTreeMap<PathBuf, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    browser_pages_in(&browser_runtime(std::env::var_os("XDG_RUNTIME_DIR"), std::env::var_os("XDG_STATE_HOME"), &home))
}

/// Where terminal-browser's `terminal-browser-HASH` directories are, as
/// its `store/src/paths.ts` puts them: `$XDG_RUNTIME_DIR`, else its state
/// home, `$XDG_STATE_HOME` when absolute, else `~/.local/state` on every
/// system (not zydra's own state directory, which differs on macOS).
fn browser_runtime(runtime: Option<OsString>, state: Option<OsString>, home: &Path) -> PathBuf {
    if let Some(runtime) = runtime.filter(|dir| !dir.is_empty()) {
        return runtime.into();
    }
    state.map(PathBuf::from).filter(|state| state.is_absolute()).unwrap_or_else(|| home.join(".local").join("state"))
}

fn browser_pages_in(runtime: &Path) -> BTreeMap<PathBuf, String> {
    let mut pages = BTreeMap::new();
    let Ok(dirs) = fs::read_dir(runtime) else { return pages };
    let sockets = dirs
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("terminal-browser"))
        .filter_map(|entry| fs::read_dir(entry.path().join("instances")).ok())
        .flat_map(|instances| instances.flatten().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "sock"))
        .take(32);
    for socket in sockets {
        if let Some((tty, url)) = browser_state(&socket) {
            pages.insert(tty, url);
        }
    }
    pages
}

fn browser_state(socket: &Path) -> Option<(PathBuf, String)> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(BROWSER_WAIT)).ok()?;
    stream.set_write_timeout(Some(BROWSER_WAIT)).ok()?;
    // Released versions answer only a request with a string `id`.
    stream.write_all(b"{\"id\":\"zydra\",\"cmd\":\"state\"}\n").ok()?;
    let mut line = Vec::new();
    BufReader::new((&stream).take(1 << 20)).read_until(b'\n', &mut line).ok()?;
    let answer: serde_json::Value = serde_json::from_slice(&line).ok()?;
    let data = answer.get("data").filter(|_| answer["ok"] == true)?;
    let tty = data["tty"].as_str()?;
    let url = data["url"].as_str().filter(|url| page(url))?;
    Some((PathBuf::from(tty), url.to_owned()))
}

/// The folder a restored window starts in: an absolute, normal path that
/// is still a folder; None otherwise (the server's own folder then). A
/// program could have pointed OSC 7 anywhere, so it is checked at launch.
pub fn start_dir(cwd: &str) -> Option<PathBuf> {
    let path = Path::new(cwd);
    let normal = path.components().all(|part| matches!(part, std::path::Component::RootDir | std::path::Component::Normal(_)));
    (normal && path.is_absolute() && cwd.len() <= 4096 && !cwd.chars().any(char::is_control))
        .then(|| path.to_path_buf())
        .filter(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use zydra_layout::{Column, Row, StackWindow};

    use super::*;

    fn saved() -> Saved {
        let column = |id| Column { virtual_x: i64::from(id), width_milli: 500, windows: vec![StackWindow { app_id: id, height_milli: 1000 }] };
        let rows = vec![Row { remembered_focus: Some(2), columns: vec![column(1), column(2)], ..Row::empty(RowMeta { name: "1".into(), accent: 2 }, 2) }];
        let window = |handle, cwd: &str| SavedWindow::shell(handle, format!("w{handle}"), Some(cwd.into()));
        let plane = Plane { rows, active_row: 0, focused: Some(2), boxy: false };
        Saved::new(plane, LayoutMode::Tiling, Floats::default(), vec![window(1, "/tmp"), window(2, "/")])
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zydra-persist-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_saved_layout_loads_back_the_same() {
        let dir = scratch("round");
        let path = dir.join("local.json");
        let mut session = saved();
        session.windows[1] = SavedWindow { kind: Kind::Browser, url: Some("https://zydra.sh/x".into()), ..SavedWindow::shell(2, "page".into(), None) };
        save(&path, &session).unwrap();
        assert_eq!(load(&path), Loaded::Saved(session));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_saver_writes_off_the_caller_and_the_newest_layout_wins() {
        let dir = scratch("saver");
        let path = dir.join("local.json");
        let mut saver = Saver::new(None, |_| {});
        let mut newer = saved();
        newer.plane.focused = Some(1);
        saver.layout_with(path.clone(), saved(), Extras::default());
        saver.layout_with(path.clone(), newer.clone(), Extras::default());
        saver.finish();
        assert_eq!(load(&path), Loaded::Saved(newer));
        // A finished saver drops what comes later.
        saver.layout_with(path.clone(), saved(), Extras::default());
        assert!(matches!(load(&path), Loaded::Saved(saved) if saved.plane.focused == Some(1)));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The kept text goes beside the session, mode 0600, and goes when it
    /// is no longer kept; a removal after a save removes both files.
    #[test]
    fn kept_text_is_written_beside_the_session_and_removed_with_it() {
        let dir = scratch("texts");
        let path = dir.join("local.json");
        let mut saver = Saver::new(None, |_| {});
        let texts = BTreeMap::from([(1, "$ make\nok".to_owned())]);
        saver.layout_with(path.clone(), saved(), Extras { browsers: Vec::new(), texts: Some(texts.clone()) });
        saver.finish();
        assert_eq!(load_texts(&path), texts);
        assert_eq!(fs::metadata(text_path(&path)).unwrap().permissions().mode() & 0o777, 0o600);
        let mut saver = Saver::new(None, |_| {});
        saver.layout_with(path.clone(), saved(), Extras::default());
        saver.finish();
        assert!(load_texts(&path).is_empty() && !text_path(&path).exists(), "text kept after the setting went off");
        let mut saver = Saver::new(None, |_| {});
        saver.layout_with(path.clone(), saved(), Extras { browsers: Vec::new(), texts: Some(texts) });
        saver.remove(path.clone());
        saver.finish();
        assert!(!path.exists() && !text_path(&path).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_moved_aside() {
        let dir = scratch("bad");
        let path = dir.join("local.json");
        fs::write(&path, "{not json").unwrap();
        assert_eq!(load(&path), Loaded::Broken { aside: dir.join("local.json.bad") });
        assert!(!path.exists() && dir.join("local.json.bad").exists());
        let mut twice = saved();
        twice.windows[1].handle = 1;
        save(&path, &twice).unwrap();
        assert!(matches!(load(&path), Loaded::Broken { .. }), "a window saved twice");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A GUI app's tile is in the plane but has no terminal to save: the
    /// file still loads (the app's place goes at restore), instead of the
    /// whole session being called broken and moved aside.
    #[test]
    fn a_plane_window_without_a_record_still_loads() {
        let dir = scratch("unrecorded");
        let path = dir.join("local.json");
        let mut one = saved();
        one.windows.pop();
        save(&path, &one).unwrap();
        assert!(matches!(load(&path), Loaded::Saved(_)), "the session was dropped");
        assert!(!dir.join("local.json.bad").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A newer format is kept whole as `NAME.json.vN`, never `.bad`; an
    /// older one (version 1, before `kind`) reads as shells.
    #[test]
    fn a_newer_version_is_kept_aside_and_an_older_one_reads() {
        let dir = scratch("versions");
        let path = dir.join("local.json");
        let newer = r#"{"version":3,"rows":[],"active_row":0,"focused":null,"windows":[],"tabs":{}}"#;
        fs::write(&path, newer).unwrap();
        assert_eq!(load(&path), Loaded::Newer { version: 3, aside: dir.join("local.json.v3") });
        assert_eq!(fs::read_to_string(dir.join("local.json.v3")).unwrap(), newer);
        assert!(!path.exists() && !dir.join("local.json.bad").exists());
        let mut old = serde_json::to_value(saved()).unwrap();
        old["version"] = 1.into();
        for window in old["windows"].as_array_mut().unwrap() {
            window.as_object_mut().unwrap().remove("kind");
        }
        fs::write(&path, old.to_string()).unwrap();
        assert_eq!(load(&path), Loaded::Saved(saved()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_session_saves_its_own_file() {
        let name = |socket: &str| path(Path::new(socket)).file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(name("/run/user/1000/zydra/local.sock"), "local.json");
        assert_eq!(name("/run/user/1000/zydra/work.sock"), "work.json");
        assert_eq!(name("/tmp/zydra-1000/a.b.sock"), "a.b.json");
        assert_eq!(text_path(Path::new("/s/work.json")), Path::new("/s/work.scrollback.json"));
    }

    #[test]
    fn only_folders_that_exist_and_known_agents_come_back() {
        assert_eq!(start_dir("/"), Some(PathBuf::from("/")));
        assert_eq!(start_dir("relative/dir"), None);
        assert_eq!(start_dir("/tmp/../etc"), None);
        assert_eq!(start_dir("/no/such/folder/zydra"), None);
        assert_eq!(resume_line("claude"), Some("claude --continue"));
        assert_eq!(resume_line("vim"), None);
    }

    /// Agents are known by name, by their command, or by the npm script
    /// an interpreter runs; nothing else is.
    #[test]
    fn known_agents_are_found_by_name_command_or_script() {
        assert_eq!(agent_named("claude", &[]), Some("claude"));
        assert_eq!(agent_named("node", &["/usr/bin/node", "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"]), Some("claude"));
        assert_eq!(agent_named("MainThread", &["/nix/store/x-codex/bin/codex", "resume"]), Some("codex"));
        assert_eq!(agent_named("node", &["node", "server.js"]), None);
        assert_eq!(agent_named("bash", &["bash", "claude"]), None, "an argument to a shell is not the agent");
        assert_eq!(agent_named("vim", &["vim", "claude"]), None);
    }

    /// terminal-browser in a terminal's foreground is known by its program,
    /// never by a file named after it.
    #[test]
    fn terminal_browser_is_known_by_its_program() {
        assert!(runs_browser(&["/home/u/.local/bin/terminal-browser", "https://x"]));
        assert!(runs_browser(&["/nix/store/a-terminal-browser-0.1.0/electron/electron", "/nix/store/a-terminal-browser-0.1.0/cli/main.js"]));
        assert!(runs_browser(&["node", "/home/u/.local/share/terminal-browser-1bc861c0/cli.js"]));
        assert!(!runs_browser(&["vim", "/home/u/terminal-browser-notes.txt"]));
        assert!(!runs_browser(&["bash"]));
    }

    /// What each saved window opens as, with and without "Reopen my
    /// commands" and GUI apps in tiles.
    #[test]
    fn each_kind_reopens_as_the_settings_allow() {
        let window = |kind, command: Option<&str>| SavedWindow { kind, command: command.map(str::to_owned), ..SavedWindow::shell(1, String::new(), None) };
        let agent = SavedWindow { agent: Some("claude".into()), ..window(Kind::Shell, None) };
        assert_eq!(reopen(&agent, true, false), Reopen::Shell { resume: Some("claude --continue") });
        assert_eq!(reopen(&agent, false, false), Reopen::Shell { resume: None });
        let htop = window(Kind::Command, Some("htop"));
        assert_eq!(reopen(&htop, true, false), Reopen::Command { line: "htop".into(), name: "htop".into(), embed: false });
        assert_eq!(reopen(&htop, false, false), Reopen::Shell { resume: None });
        assert_eq!(reopen(&window(Kind::Command, Some("rm -rf x\nreboot")), true, false), Reopen::Shell { resume: None }, "two lines");
        let page = SavedWindow { url: Some("https://example.com/a b?q='x'".into()), ..window(Kind::Browser, None) };
        assert_eq!(
            reopen(&page, false, false),
            Reopen::Command { line: "terminal-browser 'https://example.com/a b?q='\\''x'\\'''".into(), name: "terminal-browser".into(), embed: true }
        );
        let odd = SavedWindow { url: Some("javascript:alert(1)".into()), ..window(Kind::Browser, None) };
        assert_eq!(reopen(&odd, true, false), Reopen::Command { line: "terminal-browser".into(), name: "terminal-browser".into(), embed: true });
        assert_eq!(reopen(&window(Kind::Code, None), false, false), Reopen::Command { line: "tode".into(), name: "tode".into(), embed: true });
        let app = SavedWindow { name: Some("Firefox".into()), ..window(Kind::App, Some("firefox --name firefox")) };
        assert_eq!(reopen(&app, false, true), Reopen::App { name: "Firefox".into(), command: "firefox --name firefox".into() });
        assert_eq!(reopen(&app, true, false), Reopen::No("GUI apps in tiles are off"));
        assert_eq!(reopen(&window(Kind::Other, None), true, true), Reopen::No("it was not started here"));
    }

    #[test]
    fn the_notice_leads_with_the_count_and_what_did_not_come_back() {
        let summary = Summary {
            back: 4,
            workspaces: 2,
            resumed: vec!["claude --continue".into()],
            reopened: vec!["htop".into(), "terminal-browser".into()],
            as_shells: Vec::new(),
            lost: vec![("Firefox".into(), "GUI apps in tiles are off".into())],
            gone_folders: vec!["/home/u/old".into()],
            ..Summary::default()
        };
        let (title, body) = summary.notice();
        assert_eq!(title, "Restored after a restart");
        assert_eq!(
            body,
            "4 windows in 2 workspaces came back. Not back: Firefox (GUI apps in tiles are off). Resumed: claude --continue. Reopened: htop, terminal-browser. Gone, opened in your home: /home/u/old."
        );
        let one = Summary { back: 1, workspaces: 1, as_shells: vec!["claude".into()], ..Summary::default() };
        assert_eq!(one.notice().1, "1 window in 1 workspace came back. As shells, Reopen my commands is off: claude.");
        let updated = Summary { updated: true, ..one };
        assert_eq!(updated.notice(), ("Zydra was updated and restarted".into(), "Windows and folders are back, earlier text isn't. Keep terminal text: Alt+M, Settings. As shells, Reopen my commands is off: claude.".into()));
        let lost = Summary { lost: vec![("Firefox".into(), "it did not start".into())], text_kept: true, ..updated };
        assert!(lost.notice().1.starts_with("1 window in 1 workspace came back. Not back: Firefox"), "{:?}", lost.notice());
        let broken = unrestored(&Loaded::Broken { aside: "/s/work.json.bad".into() }, true).unwrap();
        assert!(broken.1.contains("work.json.bad") && broken.1.contains("started fresh"), "{broken:?}");
        assert_eq!(unrestored(&Loaded::Nothing, false), None);
        assert_eq!(unrestored(&Loaded::Nothing, true), Some(("Zydra was updated and restarted".into(), "No saved windows were found.".into())));
    }

    /// terminal-browser keeps its sockets in `$XDG_RUNTIME_DIR`, else in
    /// its state home: `$XDG_STATE_HOME` when absolute, else
    /// `~/.local/state`, on macOS too (its `store/src/paths.ts`).
    #[test]
    fn terminal_browsers_sockets_are_looked_for_where_it_makes_them() {
        let home = Path::new("/Users/me");
        assert_eq!(browser_runtime(Some("/run/user/501".into()), Some("/s".into()), home), PathBuf::from("/run/user/501"));
        assert_eq!(browser_runtime(None, Some("/s".into()), home), PathBuf::from("/s"));
        assert_eq!(browser_runtime(None, None, home), PathBuf::from("/Users/me/.local/state"));
        assert_eq!(browser_runtime(None, Some("state".into()), home), PathBuf::from("/Users/me/.local/state"), "a relative XDG_STATE_HOME is not used");
    }

    /// The saver asks each terminal-browser's control socket for its page
    /// and matches it to the window by its terminal.
    #[test]
    fn a_browsers_page_is_found_by_its_terminal() {
        // Under /tmp: a socket's path fits in 104 bytes on macOS, whose
        // temporary directory takes half of that.
        let dir = PathBuf::from(format!("/tmp/zydra-tb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let instances = dir.join("terminal-browser-1bc861c0").join("instances");
        fs::create_dir_all(&instances).unwrap();
        let listener = UnixListener::bind(instances.join("k1.sock")).unwrap();
        // A stale socket nobody listens on is skipped.
        drop(UnixListener::bind(instances.join("k2.sock")).unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            assert_eq!(request, "{\"id\":\"zydra\",\"cmd\":\"state\"}\n");
            (&stream).write_all(b"{\"ok\":true,\"data\":{\"tty\":\"/dev/pts/7\",\"url\":\"https://zydra.sh/\",\"title\":\"Zydra\"}}\n").unwrap();
        });
        assert_eq!(browser_pages_in(&dir), BTreeMap::from([(PathBuf::from("/dev/pts/7"), "https://zydra.sh/".to_owned())]));
        server.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
