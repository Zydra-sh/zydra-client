// SPDX-License-Identifier: AGPL-3.0-only
//! The daily usage report: at most one a UTC day, with no ID (README,
//! "The usage report"; the Privacy Policy's "The zydra app").
//!
//! While zydra runs it appends lines like `session 754` or `program nvim`
//! to `usage/YYYY-MM-DD.log` in the config directory, the UTC day's file.
//! The client and the local desktop's server both append, a line per
//! write, so neither needs a lock. The first launch of a UTC day folds the
//! last earlier unreported day into a [`DayReport`], checks the whole
//! [`Usage`] against the word lists in `zydra_proto::usage`, writes it to
//! `telemetry.jsonl` and posts it, all on a background thread: 5 s at most,
//! no retry, never waited for, its result only in `--log`.
//!
//! The first run says so before anything else happens ([`NOTICE`]): a line
//! on the terminal, and a toast once a desktop is open, since the desktop
//! covers the line. The notice counts as shown when that toast is up; until
//! then every launch says it again. Nothing is recorded before it was
//! shown, and the launch that shows it sends nothing.
//!
//! The switches ([`Telemetry::off`]) are `DO_NOT_TRACK`,
//! `ZYDRA_NO_TELEMETRY`, a CI machine and `telemetry = false` in
//! `config.toml`. A development build never sends ([`dev_build`]). Off
//! records nothing, deletes the day files and sends nothing.
//! `telemetry.json` holds what the reports need to remember ([`State`]).

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zydra_proto::usage::{self, DayReport, Usage};

use crate::cli::Desk;
use crate::config::Dirs;
use crate::settings::{self, Field};
use crate::term::profile::Terminal;

/// The line the first run prints.
pub const NOTICE: &str =
    "zydra sends a small daily usage report (no account, no ID, no file names). See what's sent: zydra telemetry status. Turn it off: zydra telemetry off";
/// The same as a toast over the first desktop: its title and its line. The
/// title fits a toast's row beside the longest desktop name.
pub const TOAST: (&str, &str) = ("Daily usage report", "No account, no ID. Off: zydra telemetry off");
/// Where reports go.
pub const URL: &str = "https://zydra.sh/api/client/usage";
/// Another receiver on this machine, for tests (`http://127.0.0.1:PORT/...`).
const URL_VARIABLE: &str = "ZYDRA_TELEMETRY_URL";
/// Any of these set (to anything but empty or `0`) means a CI machine.
pub const CI_VARIABLES: &[&str] = &[
    "CI",
    "CONTINUOUS_INTEGRATION",
    "BUILD_NUMBER",
    "RUN_ID",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "CIRCLECI",
    "TRAVIS",
    "JENKINS_URL",
    "TF_BUILD",
    "TEAMCITY_VERSION",
    "CODEBUILD_BUILD_ID",
];
const STATE_FILE: &str = "telemetry.json";
const LOCK_FILE: &str = "telemetry.lock";
const LOG_FILE: &str = "telemetry.jsonl";
const USAGE_DIR: &str = "usage";
/// `telemetry.jsonl` past this size loses its older half.
const LOG_LIMIT: u64 = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(5);
/// The day v0.1.0 came out: no file of zydra's is older on anyone's
/// computer, whatever its time says.
const FIRST_RELEASE: &str = "2026-12-15";

/// An environment lookup: the process's own, or a test's.
type Env = Box<dyn Fn(&str) -> Option<OsString> + Send + Sync>;

/// A variable set to anything but empty or `0`.
fn flag(env: &dyn Fn(&str) -> Option<OsString>, name: &str) -> bool {
    env(name).is_some_and(|value| !value.is_empty() && value != "0")
}

/// The UTC day of `time`, as days since 1970-01-01.
fn day_of(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| (since.as_secs() / 86_400) as i64)
}

fn today() -> i64 {
    day_of(SystemTime::now())
}

/// `telemetry.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// The first-run notice was on screen.
    notice_shown: bool,
    /// The UTC day zydra first ran here. Only its [`usage::install_age`]
    /// bucket is sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    first_day: Option<String>,
    /// The UTC day of the last report.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sent_day: Option<String>,
}

impl State {
    fn last_sent(&self) -> Option<i64> {
        self.last_sent_day.as_deref().and_then(usage::parse_day)
    }
}

/// Why nothing is recorded or sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    DoNotTrack,
    NoTelemetry,
    /// This CI variable is set.
    Ci(&'static str),
    /// `telemetry = false` in `config.toml`, or a file or value zydra
    /// cannot read: that may have said so.
    Setting,
    /// This binary was not installed (`dev_build`).
    DevBuild,
    /// `ZYDRA_TELEMETRY_URL` names a receiver that is not on this machine.
    Receiver,
}

impl Off {
    pub fn reason(self) -> String {
        match self {
            Self::DoNotTrack => "DO_NOT_TRACK is set".into(),
            Self::NoTelemetry => "ZYDRA_NO_TELEMETRY is set".into(),
            Self::Ci(name) => format!("{name} is set, as on a CI server"),
            Self::Setting => "config.toml says so, or zydra cannot read it".into(),
            Self::DevBuild => "this is a development build".into(),
            Self::Receiver => format!("{URL_VARIABLE} is not an http address on this computer"),
        }
    }
}

/// What keeps the report off whatever `config.toml` says, for Settings.
#[cfg_attr(not(all(unix, feature = "local")), allow(dead_code))]
pub fn off_anyway() -> Option<Off> {
    off_outside(&|name| std::env::var_os(name), dev_build())
}

fn off_outside(env: &dyn Fn(&str) -> Option<OsString>, dev: bool) -> Option<Off> {
    if flag(env, "DO_NOT_TRACK") {
        return Some(Off::DoNotTrack);
    }
    if flag(env, "ZYDRA_NO_TELEMETRY") {
        return Some(Off::NoTelemetry);
    }
    if let Some(name) = CI_VARIABLES.iter().find(|name| flag(env, name)) {
        return Some(Off::Ci(name));
    }
    match test_receiver(env) {
        // A test's own receiver takes a development build's reports.
        Some(Some(_)) => None,
        Some(None) => Some(Off::Receiver),
        None => dev.then_some(Off::DevBuild),
    }
}

/// `ZYDRA_TELEMETRY_URL`: None when unset, `Some(None)` for an address that
/// is not plain `http` on this machine.
fn test_receiver(env: &dyn Fn(&str) -> Option<OsString>) -> Option<Option<String>> {
    let value = env(URL_VARIABLE).filter(|value| !value.is_empty())?;
    Some(value.into_string().ok().filter(|url| loopback(url)))
}

/// An `http://` address on 127.0.0.1, `[::1]` or localhost.
fn loopback(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    !authority.contains('@') && matches!(host, "127.0.0.1" | "::1" | "localhost")
}

/// Whether this binary is a developer's own: built without optimisation, or
/// run from cargo's target directory. Its tests and trial runs are nobody's
/// use of zydra.
fn dev_build() -> bool {
    cfg!(debug_assertions) || std::env::current_exe().and_then(|exe| exe.canonicalize()).is_ok_and(|exe| in_target_dir(&exe, Path::exists))
}

/// `target/release/zydra`, `target/TRIPLE/release/zydra` or
/// `target/release/deps/zydra-HASH`: cargo keeps `.rustc_info.json` at the
/// top of its target directory.
fn in_target_dir(exe: &Path, exists: impl Fn(&Path) -> bool) -> bool {
    exe.ancestors().skip(2).take(3).any(|dir| exists(&dir.join(".rustc_info.json")))
}

/// One fact for the day's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    /// The client was open this many seconds.
    Session(u64),
    /// A local desktop opened.
    Local,
    /// The cloud desktop opened.
    Cloud,
    /// A drawing tier: a word of `usage::TIERS`.
    Tier(&'static str),
    /// A word of `usage::TERMINALS`.
    Terminal(&'static str),
    /// A word of `usage::PROGRAMS`.
    #[cfg_attr(not(all(unix, feature = "local")), allow(dead_code))]
    Program(&'static str),
    /// `src/<path>.rs:<line>`.
    Crash(String),
}

impl Fact {
    /// The fact that a desktop of this kind opened. One on the user's own
    /// machine (`zydra ssh`) is neither of the report's two.
    pub fn opened(desk: Desk) -> Option<Self> {
        match desk {
            Desk::Local => Some(Self::Local),
            Desk::Cloud => Some(Self::Cloud),
            Desk::Own => None,
        }
    }

    fn line(&self) -> String {
        match self {
            Self::Session(seconds) => format!("session {seconds}\n"),
            Self::Local => "mode local\n".into(),
            Self::Cloud => "mode cloud\n".into(),
            Self::Tier(word) => format!("tier {word}\n"),
            Self::Terminal(word) => format!("terminal {word}\n"),
            Self::Program(word) => format!("program {word}\n"),
            Self::Crash(place) => format!("crash {place}\n"),
        }
    }
}

/// A day file's lines as one day's report. A line that is not one of
/// [`Fact`]'s with a listed word is skipped.
fn fold(day: i64, text: &str) -> DayReport {
    let mut report = DayReport { day: usage::format_day(day), ..DayReport::default() };
    let push = |list: &mut Vec<String>, value: &str| {
        if !list.iter().any(|seen| seen == value) {
            list.push(value.to_owned());
        }
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else { continue };
        match key {
            "session" => {
                if let Ok(seconds) = value.parse() {
                    report.sessions.add(seconds);
                }
            }
            "mode" if value == "local" => report.local = true,
            "mode" if value == "cloud" => report.cloud = true,
            "tier" if usage::TIERS.contains(&value) => push(&mut report.tiers, value),
            "terminal" if usage::TERMINALS.contains(&value) => push(&mut report.terminals, value),
            "program" if usage::PROGRAMS.iter().any(|(_, word)| *word == value) => push(&mut report.programs, value),
            "crash" if usage::crash_place(value) && report.crashes.len() < usage::MAX_CRASHES => push(&mut report.crashes, value),
            _ => {}
        }
    }
    report
}

/// The report's files in the config directory, and what switches it.
struct Telemetry {
    dirs: Dirs,
    env: Env,
    dev: bool,
}

impl Telemetry {
    /// This process's; None without a home directory.
    fn here() -> Option<Self> {
        Some(Self { dirs: Dirs::locate()?, env: Box::new(|name| std::env::var_os(name)), dev: dev_build() })
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dirs.config.join(name)
    }

    /// What turns the report off, if anything. The environment's switches
    /// come first: they win over the setting.
    fn off(&self) -> Option<Off> {
        off_outside(&*self.env, self.dev).or_else(|| (!settings::telemetry(&self.file(settings::FILE))).then_some(Off::Setting))
    }

    /// Whether facts are recorded now; the panic hook goes by the answer.
    fn recording(&self) -> bool {
        let recording = self.off().is_none() && self.state().notice_shown;
        RECORDING.store(recording, Ordering::Relaxed);
        recording
    }

    fn url(&self) -> String {
        test_receiver(&*self.env).flatten().unwrap_or_else(|| URL.into())
    }

    /// `telemetry.json`. One that is there but cannot be read counts as a
    /// first run that already sent today's report.
    fn state(&self) -> State {
        match fs::read(self.file(STATE_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).ok().filter(|state: &State| state.last_sent_day.is_none() || state.last_sent().is_some()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(State::default()),
            Err(_) => None,
        }
        .unwrap_or_else(|| State { last_sent_day: Some(usage::format_day(today())), ..State::default() })
    }

    fn save_state(&self, state: &State) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
        bytes.push(b'\n');
        self.dirs.write_private(&self.file(STATE_FILE), &bytes)
    }

    /// The file that `telemetry.json`'s writers lock.
    fn lock_file(&self) -> io::Result<File> {
        crate::config::create_private_dir(&self.dirs.config)?;
        // Not for appending: Windows locks no file opened that way.
        crate::config::private_file(&self.file(LOCK_FILE))
    }

    /// The notice is on screen: from now on facts are recorded, and the
    /// next launch may send.
    fn notice_shown(&self, today: i64) -> io::Result<()> {
        let lock = self.lock_file()?;
        lock.lock()?;
        let mut state = self.state();
        state.notice_shown = true;
        if state.first_day.is_none() {
            state.first_day = Some(usage::format_day(self.first_ran(today)));
        }
        let _ = settings::announce_telemetry(&self.file(settings::FILE));
        self.save_state(&state)
    }

    /// The day zydra first ran here: today, or for someone who had it
    /// before it kept that day, the oldest of its files' times.
    fn first_ran(&self, today: i64) -> i64 {
        let released = usage::parse_day(FIRST_RELEASE).unwrap_or(today);
        let Ok(entries) = fs::read_dir(&self.dirs.config) else { return today };
        // `DirEntry::metadata` is a link's own: a config.toml linked from
        // the Nix store is not from 1970.
        let times = entries.flatten().filter_map(|entry| entry.metadata().ok()).filter(|metadata| !metadata.is_dir()).flat_map(|metadata| [metadata.modified().ok(), metadata.created().ok()]);
        times.flatten().map(day_of).filter(|day| (released..today).contains(day)).min().unwrap_or(today)
    }

    /// Appends `fact` to day `day`'s file, if facts are recorded.
    fn record(&self, day: i64, fact: &Fact) {
        if self.recording() {
            let _ = self.append(day, fact);
        }
    }

    fn append(&self, day: i64, fact: &Fact) -> io::Result<()> {
        let dir = self.file(USAGE_DIR);
        crate::config::create_private_dir(&dir)?;
        // One write per line: appends from the client and the server never
        // interleave inside a line.
        append_private(&dir.join(format!("{}.log", usage::format_day(day))))?.write_all(fact.line().as_bytes())
    }

    /// Off deletes what waited to be reported. A development build is off
    /// for itself alone: the files are the installed zydra's.
    fn turned_off(&self, off: Off) {
        if !matches!(off, Off::DevBuild | Off::Receiver) {
            self.clear_pending();
        }
    }

    /// Deletes every day file.
    fn clear_pending(&self) {
        let _ = fs::remove_dir_all(self.file(USAGE_DIR));
    }

    /// The day files: day and path, oldest first.
    fn pending(&self) -> Vec<(i64, PathBuf)> {
        let Ok(entries) = fs::read_dir(self.file(USAGE_DIR)) else { return Vec::new() };
        let mut days: Vec<(i64, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Some((usage::parse_day(name.strip_suffix(".log")?)?, entry.path()))
            })
            .collect();
        days.sort();
        days
    }

    /// What a report sent on `today` says about the last earlier day zydra
    /// was used, if that is at most [`usage::REPORT_DAYS_BACK`] days back. A
    /// day the client opened no desktop on was not used, whatever the local
    /// desktop's server noted.
    fn last_day(&self, today: i64) -> Option<DayReport> {
        let recent = self.pending().into_iter().rev().filter(|(day, _)| (today - usage::REPORT_DAYS_BACK..today).contains(day));
        let used = |text: &String| text.lines().any(|line| line.starts_with("mode ") || line.starts_with("session "));
        recent.filter_map(|(day, path)| Some((day, fs::read_to_string(path).ok().filter(used)?))).map(|(day, text)| fold(day, &text)).next()
    }

    /// The report of a launch on `today`.
    fn body(&self, state: &State, today: i64) -> Usage {
        let first = state.first_day.as_deref().and_then(usage::parse_day).unwrap_or_else(|| self.first_ran(today));
        let last = state.last_sent();
        Usage {
            v: usage::VERSION,
            version: env!("CARGO_PKG_VERSION").into(),
            os: os_word().into(),
            arch: arch_word().into(),
            channel: crate::update::channel().into(),
            install_age: usage::install_age(today - first).into(),
            new_week: last.map(usage::week_of) != Some(usage::week_of(today)),
            new_month: last.map(usage::month_of) != Some(usage::month_of(today)),
            report: self.last_day(today),
        }
    }

    /// Takes `today`'s report: None when it is off, before the notice, or
    /// once it went. The day is marked sent on disk before the report
    /// leaves, under a lock, so two launches at once never both send. The
    /// day files it covers go, and the older ones with them, unsent. The
    /// report is in `telemetry.jsonl` before it is returned.
    fn take_report(&self, today: i64) -> Option<Usage> {
        let lock = self.lock_file().ok()?;
        // Another launch is taking it now.
        lock.try_lock().ok()?;
        let mut state = self.state();
        if !self.recording() || state.last_sent().is_some_and(|last| last >= today) {
            return None;
        }
        let body = self.body(&state, today);
        // Never one the receiver would refuse.
        body.check().ok()?;
        state.last_sent_day = Some(usage::format_day(today));
        self.save_state(&state).ok()?;
        for (_, path) in self.pending().into_iter().filter(|(day, _)| *day < today) {
            let _ = fs::remove_file(path);
        }
        self.append_log(today, &body).ok()?;
        Some(body)
    }

    /// Appends a report to `telemetry.jsonl` with its day. Past
    /// [`LOG_LIMIT`] the older half of the file goes first.
    fn append_log(&self, day: i64, body: &Usage) -> io::Result<()> {
        #[derive(Serialize)]
        struct Entry<'a> {
            day: String,
            body: &'a Usage,
        }
        let mut line = serde_json::to_vec(&Entry { day: usage::format_day(day), body }).map_err(io::Error::other)?;
        line.push(b'\n');
        let path = self.file(LOG_FILE);
        if fs::metadata(&path).map_or(0, |metadata| metadata.len()) + line.len() as u64 > LOG_LIMIT {
            let old = fs::read(&path)?;
            let half = old.len() / 2;
            // The newer half, from a line's start.
            let start = old[half..].iter().position(|byte| *byte == b'\n').map_or(old.len(), |at| half + at + 1);
            self.dirs.write_private(&path, &old[start..])?;
        }
        append_private(&path)?.write_all(&line)
    }

    /// Sends `today`'s report if it is due.
    fn send(&self, today: i64) {
        let Some(body) = self.take_report(today) else { return };
        let url = self.url();
        match post(&url, &body) {
            Ok(status) => crate::session::log(format_args!("usage report: {status}")),
            Err(error) => crate::session::log(format_args!("usage report: {url}: {error}")),
        }
    }
}

/// One POST: 5 s in all, no redirect, any status taken as the answer.
fn post(url: &str, body: &Usage) -> Result<u16, String> {
    let json = serde_json::to_string(body).map_err(|error| error.to_string())?;
    let request = crate::update::agent(TIMEOUT).post(url).config().http_status_as_error(false).max_redirects(0);
    // A test's receiver on this machine: never through a proxy.
    let request = if loopback(url) { request.proxy(None) } else { request };
    let response = request.build().header("content-type", "application/json").send(json).map_err(|error| error.to_string())?;
    Ok(response.status().as_u16())
}

fn append_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn os_word() -> &'static str {
    match std::env::consts::OS {
        word @ ("linux" | "macos" | "windows" | "freebsd") => word,
        _ => "other",
    }
}

fn arch_word() -> &'static str {
    match std::env::consts::ARCH {
        word @ ("x86_64" | "aarch64") => word,
        _ => "other",
    }
}

// --- What a process records --------------------------------------------

/// One run of the client, from its launch to its end.
pub struct Run {
    started: Instant,
    /// The first-run notice waits for a desktop to show over.
    notice: bool,
    /// A desktop opened.
    open: bool,
    /// What this run recorded so far.
    facts: Vec<Fact>,
}

impl Run {
    /// A desktop launch (`zydra`, `zydra cloud`, `zydra window`), before it
    /// takes the terminal over: the notice on a first run, else the day's
    /// report from a background thread. Returns at once.
    pub fn launch() -> Self {
        let mut run = Self { started: Instant::now(), notice: false, open: false, facts: Vec::new() };
        let Some(here) = Telemetry::here() else { return run };
        if let Some(off) = here.off() {
            here.turned_off(off);
        } else if here.recording() {
            // Not joined: a send still running at exit is dropped.
            let _ = std::thread::Builder::new().name("zydra-usage".into()).spawn(move || here.send(today()));
        } else {
            run.notice = say(NOTICE);
        }
        run
    }

    /// A desktop is open, with these facts. True when the notice is still
    /// to be shown: the caller shows [`TOAST`] over the desktop now. One
    /// that has no toast (`toasts` false) leaves the notice to another run:
    /// its printed line may be on a terminal nobody looks at. The files are
    /// written on a thread of their own, so a slow disk never holds a frame.
    pub fn opened(&mut self, facts: impl IntoIterator<Item = Fact>, toasts: bool) -> bool {
        self.open = true;
        let mut new: Vec<Fact> = Vec::new();
        for fact in facts {
            if !self.facts.contains(&fact) && !new.contains(&fact) {
                new.push(fact);
            }
        }
        self.facts.extend(new.iter().cloned());
        let notice = toasts && std::mem::take(&mut self.notice);
        if notice || !new.is_empty() {
            let _ = std::thread::Builder::new().name("zydra-usage".into()).spawn(move || {
                let Some(here) = Telemetry::here().filter(|here| here.off().is_none()) else { return };
                if notice && let Err(error) = here.notice_shown(today()) {
                    crate::session::log(format_args!("usage report: {STATE_FILE}: {error}"));
                }
                for fact in &new {
                    here.record(today(), fact);
                }
            });
        }
        notice
    }

    /// The client ends: how long it was open, and again what it recorded,
    /// for a run that ends on a later day than it began.
    pub fn ended(&self) {
        if !self.open {
            return;
        }
        let Some(here) = Telemetry::here() else { return };
        if here.recording() {
            for fact in self.facts.iter().chain([&Fact::Session(self.started.elapsed().as_secs())]) {
                let _ = here.append(today(), fact);
            }
        }
    }
}

/// Prints `line` where a person can read it; false without a terminal.
fn say(line: &str) -> bool {
    if io::stderr().is_terminal() {
        writeln!(io::stderr(), "{line}").is_ok()
    } else if io::stdout().is_terminal() {
        writeln!(io::stdout(), "{line}").is_ok()
    } else {
        false
    }
}

/// Records a recognised program (`usage::PROGRAMS`' word) the local
/// desktop's server saw.
#[cfg(all(unix, feature = "local"))]
pub fn program(word: &'static str) {
    if let Some(here) = Telemetry::here() {
        here.record(today(), &Fact::Program(word));
    }
}

/// Whether the local desktop's server should look at its windows' programs
/// now. Off deletes the day files.
#[cfg(all(unix, feature = "local"))]
pub fn watching() -> bool {
    let Some(here) = Telemetry::here() else { return false };
    if let Some(off) = here.off() {
        here.turned_off(off);
    }
    here.recording()
}

/// What [`Telemetry::recording`] last answered in this process: a panic
/// must not parse `config.toml`, which may be what panicked.
static RECORDING: AtomicBool = AtomicBool::new(false);

/// Records where zydra panicked, before the hook that was there (the
/// release build aborts after the hooks run). Never the message.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if RECORDING.load(Ordering::Relaxed)
            && let Some(place) = info.location().and_then(|location| crash_place(location.file(), location.line()))
            && let Some(here) = Telemetry::here()
        {
            let _ = here.append(today(), &Fact::Crash(place));
        }
        previous(info);
    }));
}

/// The crates zydra is made of, by directory. cargo names their files
/// relative to the workspace or by full path; a dependency's always by full
/// path, under another directory.
const OWN_CRATES: &[&str] = &[
    "zydra-client",
    "zydra-proto",
    "desktop-paint",
    "timeline-format",
    "zydra-layout",
    "zydra-term-input",
    "zydra-ui",
    "zydra-agent-ui",
    "zydra-agentd",
    "zydra-brain",
];

/// A panic's file as a path from its crate's `src/`, with its line. None
/// outside zydra's own source.
fn crash_place(file: &str, line: u32) -> Option<String> {
    let file = file.replace('\\', "/");
    let path = if file.starts_with("src/") {
        file.as_str()
    } else {
        let after = |name: &&str| {
            let at = file.rfind(&format!("{name}/src/"))?;
            (at == 0 || file.as_bytes()[at - 1] == b'/').then_some(at + name.len() + 1)
        };
        &file[OWN_CRATES.iter().filter_map(after).max()?..]
    };
    Some(format!("{path}:{line}")).filter(|place| usage::crash_place(place))
}

/// The word `usage::TERMINALS` has for this terminal: what the probe found,
/// else `TERM_PROGRAM`, else what the terminal sets in the environment;
/// `other` when none of them names a listed one.
pub fn terminal(probed: Terminal) -> &'static str {
    terminal_word(&|name| std::env::var_os(name), probed)
}

fn terminal_word(env: &dyn Fn(&str) -> Option<OsString>, probed: Terminal) -> &'static str {
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty());
    let text = |name: &str| env(name).and_then(|value| value.into_string().ok()).unwrap_or_default().to_ascii_lowercase();
    match probed {
        Terminal::Kitty => return "kitty",
        Terminal::WezTerm => return "wezterm",
        Terminal::Ghostty => return "ghostty",
        Terminal::Iterm => return "iterm2",
        Terminal::Windows => return "windows-terminal",
        Terminal::Konsole => return "konsole",
        Terminal::Foot => return "foot",
        Terminal::Unknown | Terminal::Xterm | Terminal::Mlterm | Terminal::Vte | Terminal::Multiplexer => {}
    }
    match text("TERM_PROGRAM").as_str() {
        "kitty" => return "kitty",
        "ghostty" => return "ghostty",
        "wezterm" => return "wezterm",
        "iterm.app" => return "iterm2",
        "apple_terminal" => return "apple-terminal",
        "alacritty" => return "alacritty",
        "vscode" => return "vscode",
        "tmux" => return "tmux",
        "zellij" => return "zellij",
        "rio" => return "rio",
        "warpterminal" => return "warp",
        _ => {}
    }
    let term = text("TERM");
    if set("TMUX") {
        "tmux"
    } else if set("ZELLIJ") {
        "zellij"
    } else if set("WT_SESSION") {
        "windows-terminal"
    } else if set("KONSOLE_VERSION") {
        "konsole"
    } else if set("ALACRITTY_WINDOW_ID") || set("ALACRITTY_SOCKET") || term == "alacritty" {
        "alacritty"
    } else if term == "xterm-kitty" {
        "kitty"
    } else if term == "xterm-ghostty" {
        "ghostty"
    } else if term.starts_with("foot") {
        "foot"
    } else if probed == Terminal::Vte && (set("GNOME_TERMINAL_SCREEN") || set("GNOME_TERMINAL_SERVICE")) {
        "gnome-terminal"
    } else {
        "other"
    }
}

// --- zydra telemetry ----------------------------------------------------

/// `zydra telemetry on|off|status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    On,
    Off,
    Status,
}

/// Runs `zydra telemetry ...`: the text it prints.
pub fn command(switch: Switch) -> io::Result<String> {
    Telemetry::here().ok_or_else(|| io::Error::other("no home directory, so no settings; nothing is sent"))?.command(switch, today())
}

impl Telemetry {
    fn command(&self, switch: Switch, today: i64) -> io::Result<String> {
        match switch {
            Switch::On => {
                self.set(true)?;
                // Whoever typed this knows of it: no notice needed.
                self.notice_shown(today)?;
                Ok(match self.off() {
                    None => "The daily usage report is on.\n".into(),
                    Some(off) => format!("Nothing is sent all the same: {}.\n", off.reason()),
                })
            }
            Switch::Off => {
                self.clear_pending();
                self.set(false)?;
                Ok("The daily usage report is off. Nothing is recorded or sent.\n".into())
            }
            Switch::Status => self.status(today),
        }
    }

    /// Writes the switch into `config.toml`, as Settings does. The load
    /// writes the file on a first run, an older version's settings in it.
    fn set(&self, on: bool) -> io::Result<()> {
        let path = self.file(settings::FILE);
        let mut settings = settings::load(&path).settings;
        let _ = settings::announce_telemetry(&path);
        settings.telemetry = on;
        settings::save(&path, &settings, &[Field::Telemetry])
    }

    fn status(&self, today: i64) -> io::Result<String> {
        let state = self.state();
        let off = self.off();
        // Today's went: the next is tomorrow's.
        let day = if state.last_sent().is_some_and(|last| last >= today) { today + 1 } else { today };
        let json = serde_json::to_string_pretty(&self.body(&state, day)).map_err(io::Error::other)?;
        let (word, next) = match off {
            Some(off) => (format!("off ({})", off.reason()), "Nothing is sent. Turned on, the next report would be:".to_owned()),
            None if !state.notice_shown => ("on, nothing sent yet".into(), "The first report, at the second launch at the earliest:".into()),
            None => ("on".into(), format!("The next report, on {} at the earliest:", usage::format_day(day))),
        };
        Ok(format!("The daily usage report: {word}\nSwitch: telemetry in {}\nReports sent so far: {}\n{next}\n{json}\n", self.file(settings::FILE).display(), self.file(LOG_FILE).display()))
    }
}

#[cfg(test)]
mod tests;
