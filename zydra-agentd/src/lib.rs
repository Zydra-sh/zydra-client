// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra agentd`: the desktop's agent host, run by the native client's local
//! desktop and by the guest desktop. It speaks ACP to the coding
//! agents' adapters (Claude Code through `claude-agent-acp`, Codex through
//! `codex-acp`, OpenCode or Hermes on the Model slot's local model through
//! `opencode acp` or `hermes acp`), one process per harness serving every
//! session, and
//! `zydra-agentd/1` ([`zydra_agent_ui::wire`]) to the desktop that started it, on its own
//! stdin and stdout. It ends when the desktop does.
//!
//! The harness logs in on this machine with its own login (`claude auth
//! login`, `codex login`); agentd never sees a token.
//!
//! It also runs jobs (ZPKM v2 spec 7): `:agent:` org headings in `~/notes`
//! (`jobs`, `scheduler`), each run a turn of the job's own session with no
//! window, only while the desktop holds an approval for the job's hash;
//! unattended permission requests get a risk level (`risk`) and a wait
//! that ends in a refusal, and each run writes a feed note (`feed`).

mod acp;
mod feed;
pub mod graph;
mod host;
mod jobs;
mod lines;
mod mcp;
mod media;
mod memory;
pub mod notes;
pub mod agent_cli;
pub mod requests;
mod risk;
mod scheduler;
mod slots;
mod store;

use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use zydra_agent_ui::wire;

use host::{Event, Host, Spawned, Spawner};

/// How often idle adapters are looked at.
const TICK: Duration = Duration::from_secs(30);

/// A harness's adapter, pinned where Zydra packages it (the Nix closure,
/// the guest image) and found on PATH otherwise.
struct Adapter {
    /// The variable that names the adapter's path, for packaging and tests.
    env: &'static str,
    /// The programs looked for on PATH, in order.
    programs: &'static [&'static str],
    /// Its arguments: OpenCode serves ACP as `opencode acp`.
    args: &'static [&'static str],
    /// How to install it, for the chat's line when none is found.
    install: &'static str,
}

fn adapter(harness: &str) -> Option<Adapter> {
    match harness {
        "claude" => Some(Adapter {
            env: "ZYDRA_CLAUDE_ACP",
            programs: &["claude-agent-acp", "claude-code-acp"],
            args: &[],
            install: "npm install -g @agentclientprotocol/claude-agent-acp, or on Nix: nix profile install github:numtide/llm-agents.nix#claude-agent-acp",
        }),
        "codex" => Some(Adapter { env: "ZYDRA_CODEX_ACP", programs: &["codex-acp"], args: &[], install: "npm install -g @agentclientprotocol/codex-acp, or on Nix: nix profile install github:numtide/llm-agents.nix#codex-acp" }),
        "opencode" => Some(Adapter { env: "ZYDRA_OPENCODE", programs: &["opencode"], args: &["acp"], install: "nix profile install github:numtide/llm-agents.nix#opencode, or npm install -g opencode-ai" }),
        "hermes" => Some(Adapter { env: "ZYDRA_HERMES", programs: &["hermes"], args: &["acp"], install: "nix profile install github:numtide/llm-agents.nix#hermes-agent, or launch the Hermes Agent recipe" }),
        _ => None,
    }
}

/// `program` on PATH.
fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// Adapters as processes of their own, each its own process group so a stop
/// takes the harness it started too.
struct Processes {
    /// Holds the empty folder each starts in, a new one each time. Some run
    /// what their own folder's settings name as soon as they start (OpenCode
    /// 1 its plugins and MCP commands), and agentd's is wherever the desktop
    /// was started; a chat's folder is the session's, from its first message
    /// on. One folder for all would keep what an agent wrote into it.
    starts: PathBuf,
}

impl Processes {
    /// Without what an agentd before this one left in `starts`.
    fn new(starts: PathBuf) -> Self {
        // Removes a symlink itself, never what it points to.
        if let Err(error) = std::fs::remove_dir_all(&starts).or_else(|_| std::fs::remove_file(&starts))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("zydra agentd: {} stays: {error}", starts.display());
        }
        Self { starts }
    }

    /// `program`, to start in a new empty folder only this user can use.
    fn command(&self, program: &Path) -> std::io::Result<(Command, PathBuf)> {
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700);
        if let Some(parent) = self.starts.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if !self.starts.symlink_metadata().is_ok_and(|metadata| metadata.is_dir()) {
            private.create(&self.starts)?;
        }
        let folder = self.starts.join(host::new_id());
        private.create(&folder)?;
        let mut command = Command::new(program);
        command.current_dir(&folder);
        Ok((command, folder))
    }
}

/// How long an agent that went on without asking, and what it started, get to
/// end by themselves once told to.
const KILL_WAIT: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(3) };

/// An adapter's process group: it, the harness it started, and what that
/// runs. The group's number is the adapter's, which stays taken until the
/// adapter is waited for; from then on it can be another's.
#[derive(Clone)]
struct Group {
    id: u32,
    state: Arc<Mutex<Ending>>,
}

#[derive(Default)]
struct Ending {
    waited: bool,
    /// The kill on its way ([`Group::kill`]).
    kill: Option<std::thread::JoinHandle<()>>,
}

impl Group {
    fn of(child: &std::process::Child) -> Self {
        Self { id: child.id(), state: Arc::default() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Ending> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Only before the adapter was waited for.
    fn signal(&self, signal: i32) {
        if let Some(group) = i32::try_from(self.id).ok().filter(|id| *id > 1) {
            // SAFETY: kill has no memory preconditions; the group is the
            // adapter's own.
            unsafe {
                libc::kill(-group, signal);
            }
        }
    }

    /// Asks all of the group to end. What the agent started for you, a
    /// database or a dev server, takes the time it needs to save.
    fn stop(&self) {
        if !self.state().waited {
            self.signal(libc::SIGTERM);
        }
    }

    /// Ends all of the group: it is asked, and killed [`KILL_WAIT`] later.
    /// For an agent that went on without asking.
    fn kill(&self) {
        let mut state = self.state();
        if state.waited || state.kill.is_some() {
            return;
        }
        self.signal(libc::SIGTERM);
        let group = self.clone();
        state.kill = Some(std::thread::spawn(move || {
            std::thread::sleep(KILL_WAIT);
            // `wait` holds the number until this ends.
            group.signal(libc::SIGKILL);
        }));
    }

    /// Waits for the adapter, and first for a kill on its way: the adapter
    /// can end before what it started does.
    fn wait(&self, child: &mut std::process::Child) -> String {
        self.wait_unreaped();
        let kill = self.state().kill.take();
        if let Some(kill) = kill {
            let _ = kill.join();
        }
        let mut state = self.state();
        state.waited = true;
        child.wait().map_or_else(|error| error.to_string(), |status| status.to_string())
    }

    /// Until the adapter ended, its number still taken.
    fn wait_unreaped(&self) {
        loop {
            // SAFETY: siginfo_t is plain data, and waitid writes into it.
            let ended = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(libc::P_PID, self.id as libc::id_t, &raw mut info, libc::WEXITED | libc::WNOWAIT)
            };
            if ended == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return;
            }
        }
    }
}

impl Spawner for Processes {
    fn spawn(&mut self, harness: &str, env: &[(String, String)]) -> Result<Spawned, String> {
        let label = self.label(harness);
        let Some(adapter) = adapter(harness) else { return Err(format!("Zydra knows no harness called {harness}")) };
        let program = std::env::var_os(adapter.env).map(PathBuf::from).filter(|path| is_executable(path)).or_else(|| adapter.programs.iter().find_map(|program| on_path(program)));
        let Some(program) = program else {
            return Err(format!("{label}'s ACP adapter ({}) isn't installed on this machine. Install it with: {}", adapter.programs[0], adapter.install));
        };
        let (mut command, folder) = self.command(&program).map_err(|error| format!("{label} didn't start: {}: {error}", self.starts.display()))?;
        command.args(adapter.args).envs(env.iter().map(|(key, value)| (key, value))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).process_group(0);
        // The adapter runs this machine's own `claude`, logged in with its
        // own login.
        if harness == "claude" && std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none()
            && let Some(claude) = on_path("claude")
        {
            command.env("CLAUDE_CODE_EXECUTABLE", claude);
        }
        if harness == "codex" && std::env::var_os("CODEX_PATH").is_none()
            && let Some(codex) = on_path("codex")
        {
            command.env("CODEX_PATH", codex);
        }
        let mut child = command.spawn().map_err(|error| {
            let _ = std::fs::remove_dir_all(&folder);
            format!("{label} didn't start ({}): {error}", program.display())
        })?;
        eprintln!("zydra agentd: started {} for {harness} (pid {})", program.display(), child.id());
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let group = Group::of(&child);
        let (stopped, killed) = (group.clone(), group.clone());
        Ok(Spawned {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stop: Box::new(move || stopped.stop()),
            kill: Box::new(move || killed.kill()),
            wait: Box::new(move || {
                let how = group.wait(&mut child);
                let _ = std::fs::remove_dir_all(folder);
                how
            }),
        })
    }
}

/// The folder agentd keeps desktop `name`'s sessions in, under the desktop's
/// state folder `root`.
fn state_dir(root: &Path, name: &str) -> PathBuf {
    root.join("agentd").join(name)
}

/// The harness new sessions use: `ZYDRA_AGENT` (claude or codex), else
/// Claude Code.
fn default_harness() -> String {
    std::env::var("ZYDRA_AGENT").ok().filter(|harness| adapter(harness).is_some()).unwrap_or_else(|| "claude".into())
}

/// `zydra agentd [-s NAME]`, as the desktop starts it: `args` after
/// `agentd`, the desktop's state folder `root` (`~/.local/state/zydra`),
/// and the desktop name without `-s`.
pub fn run(args: Vec<OsString>, root: &Path, default_name: &str) -> ExitCode {
    if args.first().is_some_and(|first| first == "mcp") {
        return run_mcp(&args[1..]);
    }
    // The forced command of a key another machine asks with (`requests`).
    if args.first().is_some_and(|first| first == "request") {
        return requests::main(&args[1..]);
    }
    if args.first().is_some_and(|first| first == "notes") {
        return notes::main(&args[1..]);
    }
    // The bounded worker that decodes a picture or video (`media`).
    if args.first().is_some_and(|first| first == "decode") {
        return media::worker_main(&args[1..]);
    }
    let mut name = default_name.to_owned();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-s") => match args.next().and_then(|value| value.into_string().ok()) {
                Some(value) if value.chars().all(|char| char.is_ascii_alphanumeric() || "-_.".contains(char)) && !value.is_empty() => name = value,
                _ => {
                    eprintln!("zydra agentd: -s takes a desktop name");
                    return ExitCode::from(2);
                }
            },
            _ => {
                eprintln!("zydra agentd [-s NAME]: the desktop starts it; it speaks zydra-agentd/1 on stdin and stdout");
                return ExitCode::from(2);
            }
        }
    }
    let (events, inbox) = mpsc::channel();
    let desktop = events.clone();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str(&line) {
                Ok(message) => {
                    if desktop.send(Event::Desktop(message)).is_err() {
                        return;
                    }
                }
                Err(error) => eprintln!("zydra agentd: a line from the desktop isn't zydra-agentd/1: {error}"),
            }
        }
        let _ = desktop.send(Event::DesktopGone);
    });
    let ticks = events.clone();
    std::thread::spawn(move || {
        while ticks.send(Event::Tick).is_ok() {
            std::thread::sleep(TICK);
        }
    });
    let out = Box::new(|message: &wire::FromAgentd| {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(wire::line(message).as_bytes());
        let _ = stdout.flush();
    });
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    // Sessions get the zydra MCP server when its socket and this binary
    // are there.
    let mcp = match (mcp::listen(events.clone()), std::env::current_exe()) {
        (Ok(socket), Ok(exe)) => Some((exe, socket)),
        (Err(error), _) | (_, Err(error)) => {
            eprintln!("zydra agentd: no MCP socket, sessions get no window tools: {error}");
            None
        }
    };
    let state = state_dir(root, &name);
    let mut host = Host::new(Box::new(Processes::new(state.join("start"))), events, out, store::Store::new(state), &default_harness(), &home, mcp);
    for event in inbox {
        if matches!(event, Event::DesktopGone) {
            break;
        }
        host.handle(event);
    }
    if host.stop_all() {
        // An agent that went on without asking is being killed.
        std::thread::sleep(KILL_WAIT + Duration::from_millis(200));
    }
    ExitCode::SUCCESS
}

/// `zydra agentd mcp --socket PATH --token TOKEN`: what a session's harness
/// starts as its zydra MCP server (`mcp`).
fn run_mcp(args: &[OsString]) -> ExitCode {
    let mut socket = None;
    let mut token = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--socket") => socket = args.next().map(PathBuf::from),
            Some("--token") => token = args.next().and_then(|value| value.to_str()).map(str::to_owned),
            _ => {
                eprintln!("zydra agentd mcp --socket PATH --token TOKEN");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(socket), Some(token)) = (socket, token) else {
        eprintln!("zydra agentd mcp --socket PATH --token TOKEN");
        return ExitCode::from(2);
    };
    mcp::run(&socket, &token)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `script` in a group of its own, once it printed `up`.
    fn group(script: &str) -> (std::process::Child, Group, std::process::ChildStdout) {
        use std::io::Read;
        let mut child = Command::new("/bin/sh").args(["-c", script]).stdout(Stdio::piped()).process_group(0).spawn().unwrap();
        let group = Group::of(&child);
        let mut stdout = child.stdout.take().unwrap();
        stdout.read_exact(&mut [0; 3]).unwrap();
        (child, group, stdout)
    }

    /// An agent that went on without asking ends with all it started, also
    /// when it ends first and what it started ignores the signal.
    #[test]
    fn a_killed_adapter_leaves_nothing_running() {
        use std::io::Read;
        for (script, how) in [("trap '' TERM; sleep 60 & echo up; wait; sleep 60", "signal: 9"), ("(trap '' TERM; exec sleep 60) & sleep 0.3; echo up; sleep 60", "signal: 15")] {
            let (mut child, group, mut stdout) = group(script);
            let started = std::time::Instant::now();
            group.kill();
            assert!(group.wait(&mut child).starts_with(how), "{script}");
            // The pipe closes once nothing holds it any more.
            let _ = stdout.read_to_end(&mut Vec::new());
            assert!(started.elapsed() < Duration::from_secs(20), "{script}: {:?}", started.elapsed());
            group.kill();
            assert!(group.state().kill.is_none(), "the number is another's now");
        }
    }

    /// A stop (idle, or agentd's end) lets what the agent started save, for
    /// longer than a kill would wait, and an adapter that ends by itself
    /// leaves it alone.
    #[test]
    fn a_stopped_adapter_lets_what_it_started_save() {
        let dir = std::env::temp_dir().join(format!("zydra-agentd-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved = |file: &str| {
            let until = std::time::Instant::now() + Duration::from_secs(20);
            while !dir.join(file).exists() && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            dir.join(file).exists()
        };
        let server = format!("(trap 'sleep 2; echo > {0}/stopped; exit' TERM; while :; do sleep 0.1; done) & sleep 0.3; echo up; wait", dir.display());
        let (mut child, group_, _stdout) = group(&server);
        group_.stop();
        assert!(group_.wait(&mut child).starts_with("signal: 15"));
        assert!(saved("stopped"));
        let (mut child, group_, _stdout) = group(&format!("(sleep 2; echo > {}/left) & echo up", dir.display()));
        assert!(group_.wait(&mut child).starts_with("exit status: 0"));
        assert!(saved("left"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An adapter never starts in the folder the desktop was started in, nor
    /// in one an agent could have left something in.
    #[test]
    fn an_adapter_starts_in_a_new_empty_folder_of_agentds() {
        use std::os::unix::fs::PermissionsExt;
        let state = std::env::temp_dir().join(format!("zydra-agentd-start-{}", std::process::id()));
        let starts = state_dir(&state, "local").join("start");
        std::fs::create_dir_all(starts.join("old")).unwrap();
        let processes = Processes::new(starts.clone());
        assert!(!starts.exists(), "what the agentd before left is gone");
        let started = || {
            let (mut command, folder) = processes.command(Path::new("/bin/sh")).unwrap();
            let output = command.args(["-c", "pwd; ls -A; echo x > opencode.json"]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), folder.canonicalize().unwrap().to_string_lossy());
            assert_eq!(folder.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(folder.parent(), Some(starts.as_path()));
            folder
        };
        assert_ne!(started(), started());
        // A link in its place is taken away, its target left alone, and one
        // put there later is not followed.
        let _ = std::fs::remove_dir_all(&starts);
        let target = state.join("target");
        std::fs::create_dir_all(target.join("kept")).unwrap();
        std::os::unix::fs::symlink(&target, &starts).unwrap();
        let processes = Processes::new(starts.clone());
        assert!(target.join("kept").is_dir() && starts.symlink_metadata().is_err());
        std::os::unix::fs::symlink(&target, &starts).unwrap();
        assert!(processes.command(Path::new("/bin/sh")).is_err());
        let _ = std::fs::remove_dir_all(state);
    }
}
