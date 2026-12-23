// SPDX-License-Identifier: AGPL-3.0-only
//! The client's way to the local desktop: the Unix socket instead of SSH
//! (`LocalTransport`).
//!
//! The socket is `NAME.sock` in `socket::dir`. If nothing listens there,
//! the client starts `zydra --local-server SOCKET` in its own process group
//! with SIGHUP ignored, so the desktop outlives this terminal (the server
//! points its own stderr at `persist::log_path`); it retries for 3 s, then
//! shows the log's last line. The server writes `NAME.info` beside the
//! socket (`socket::Info`): when it names another version than this
//! client's, the client restarts an older one where only shells wait
//! (`idle`), and else asks whether to attach anyway or restart it. A connection that drops while the server process is gone starts
//! the server once more; the second time the client stops with the log's
//! last line. `zydra relay` (`super::relay`) reaches the desktop the same
//! way on the machine `zydra ssh` logged in to.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{idle, persist, process};
use super::socket::{self, Info, VERSION};
use crate::transport::{Opened, Passthrough, PtyRequest, SharedPrompt, Stop, Transport};

/// How long a started server has to listen.
const START: Duration = Duration::from_secs(3);
/// How long a server asked to stop has to go: its windows get SIGHUP, and
/// SIGKILL after 3 s. Mostly 0.1 s; one that waited for a busy disk to save
/// its windows took 10 (2026-12-22).
const STOP: Duration = Duration::from_secs(20);
/// How long another client's server, which had the lock first, has to
/// listen once ours ended for it.
const OTHER_START: Duration = Duration::from_millis(500);
/// Bytes one read from the server's socket takes: a full-window picture
/// is about 7 MB and the server's send buffer up to 4 MB, so it arrives
/// in a few reads, not one per 64 KB.
const READ: usize = 1 << 20;

/// What the info beside `socket` says, if its process still runs.
pub(super) fn running_info(socket: &Path) -> Option<Info> {
    socket::read_info(socket).filter(|info| alive(info.pid))
}

/// Whether process `pid` is still the server of `socket`'s desktop: not one
/// that got its number since, another session's, nor one that ended and
/// waits to be reaped. Where no process can be read, whether it lives.
pub(super) fn serves(pid: u32, socket: &Path) -> bool {
    alive(pid) && (!process::KNOWN || process::argv(pid).is_some_and(|argv| idle::is_server(&argv, socket)))
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    // SAFETY: signal 0 only checks that the process exists.
    let exists = pid > 0 && unsafe { libc::kill(pid, 0) == 0 };
    exists || pid > 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// One running local desktop, for `zydra ls`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Running {
    pub name: String,
    /// Its `NAME.info`: pid, version and open windows.
    pub info: Info,
}

/// The local desktops whose servers run, by name. Only `NAME.info` is
/// read; no socket is connected to.
pub fn list() -> Vec<Running> {
    let Ok(entries) = fs::read_dir(socket::dir()) else { return Vec::new() };
    let mut running: Vec<Running> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.strip_suffix(".sock")?.to_owned();
            let info = running_info(&path)?;
            Some(Running { name, info })
        })
        .collect();
    running.sort_by(|a, b| a.name.cmp(&b.name));
    running
}

/// A session saved but not running, for `zydra ls`: it comes back when it
/// is opened (`persist`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stopped {
    pub name: String,
    pub windows: usize,
}

/// The saved sessions in the state directory whose servers do not run.
pub fn saved_sessions(running: &[Running]) -> Vec<Stopped> {
    #[derive(serde::Deserialize)]
    struct Head {
        windows: Vec<serde::de::IgnoredAny>,
    }
    let Ok(entries) = fs::read_dir(persist::state_dir()) else { return Vec::new() };
    let mut stopped: Vec<Stopped> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?.strip_suffix(".json")?.to_owned();
            if name.ends_with(".scrollback") || running.iter().any(|running| running.name == name) {
                return None;
            }
            let head: Head = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            Some(Stopped { name, windows: head.windows.len() })
        })
        .collect();
    stopped.sort_by(|a, b| a.name.cmp(&b.name));
    stopped
}

/// `zydra ls`'s lines: each desktop, its windows, the command that opens
/// it, and its process; then the saved ones that come back when opened.
pub fn list_text(running: &[Running], stopped: &[Stopped]) -> String {
    let windows = |count: usize| if count == 1 { "1 window".to_owned() } else { format!("{count} windows") };
    let open = |name: &str| if name == crate::cli::DEFAULT_SESSION { "zydra".to_owned() } else { format!("zydra -s {name}") };
    let width = running.iter().map(|running| running.name.len()).chain(stopped.iter().map(|stopped| stopped.name.len())).max().unwrap_or(0);
    let counted = running.iter().map(|running| windows(running.info.windows).len()).chain(stopped.iter().map(|stopped| windows(stopped.windows).len())).max().unwrap_or(0);
    let opens = running.iter().map(|running| open(&running.name).len()).max().unwrap_or(0);
    let mut text = String::new();
    if running.is_empty() {
        text.push_str("No local desktop is running. zydra starts one.\n");
    }
    for running in running {
        let version = if running.info.version == VERSION { String::new() } else { format!(", zydra {}", running.info.version) };
        let (count, command) = (windows(running.info.windows), open(&running.name));
        text.push_str(&format!("{:width$}  {count:counted$}  {command:opens$}  (pid {}{version})\n", running.name, running.info.pid));
    }
    if !stopped.is_empty() {
        text.push_str("Saved, back when opened:\n");
        for stopped in stopped {
            text.push_str(&format!("{:width$}  {:counted$}  {}\n", stopped.name, windows(stopped.windows), open(&stopped.name)));
        }
    }
    text
}

pub struct LocalTransport {
    socket: PathBuf,
    prompt: SharedPrompt,
    tasks: Vec<JoinHandle<()>>,
    /// A protocol connection opened: a later start of the server is a
    /// restart.
    opened: bool,
    /// The server was started again after it went away.
    restarted: bool,
    /// The user chose to attach to a server of another version.
    other_version: Option<String>,
    /// The server this starts takes an older one's place (the relay stopped
    /// it): it says so.
    pub(super) updated: bool,
}

impl LocalTransport {
    /// The transport to the local desktop called `name` (`cli::valid_session`).
    pub fn for_session(name: &str, prompt: SharedPrompt) -> Self {
        Self { socket: socket::path(name), prompt, tasks: Vec::new(), opened: false, restarted: false, other_version: None, updated: false }
    }

    /// `zydra ls`'s text: the local desktops running here.
    pub fn list_running() -> String {
        let running = list();
        list_text(&running, &saved_sessions(&running))
    }

    /// The server's socket, connected: started first when nothing listens
    /// there, asked about when it runs another version.
    pub(super) async fn connect(&mut self) -> Result<UnixStream> {
        if let Ok(stream) = UnixStream::connect(&self.socket).await {
            return self.check_version(stream).await;
        }
        if self.opened {
            // The server went away under a live client.
            if std::mem::replace(&mut self.restarted, true) {
                bail!(Stop(format!("The local desktop stopped again.{}", log_tail())));
            }
        }
        self.start(self.updated).await
    }

    /// A server of another version: an older one that nothing runs in
    /// restarts on this version, else the user is asked.
    async fn check_version(&mut self, stream: UnixStream) -> Result<UnixStream> {
        // An info file left behind says nothing about what answered.
        let Some(info) = running_info(&self.socket).filter(|info| info.version != VERSION && serves(info.pid, &self.socket)) else { return Ok(stream) };
        if self.other_version.as_deref() == Some(info.version.as_str()) {
            return Ok(stream);
        }
        let interactive = self.prompt.lock().expect("prompt lock").interactive();
        if interactive && idle::restarts_unasked(&self.socket, &info).await {
            drop(stream);
            stop_server(&self.socket, info.pid).await?;
            return self.start(true).await;
        }
        // Another client restarts it at this moment: its shells went, it
        // follows. Nothing is left to ask about.
        if interactive && gone_soon(&self.socket, info.pid).await {
            drop(stream);
            return self.start(idle::older(&info.version, VERSION)).await;
        }
        let question = format!(
            "The local desktop runs zydra {}; this is zydra {VERSION}.\nEnter: attach anyway   r: restart it (your shells close)   q: quit",
            info.version
        );
        let answer = self.prompt.lock().expect("prompt lock").choose(&question, "\rrq");
        match answer {
            Some('r') => {
                drop(stream);
                stop_server(&self.socket, info.pid).await?;
                self.start(idle::older(&info.version, VERSION)).await
            }
            Some('\r') => {
                self.other_version = Some(info.version);
                Ok(stream)
            }
            // Without a terminal (`--dump`) the client attaches.
            None if !interactive => Ok(stream),
            _ => bail!(Stop(format!("The local desktop runs zydra {}; nothing was changed.", info.version))),
        }
    }

    /// Starts the server, in place of an older one when `updated`, and waits
    /// for it to listen. Another client may have started one meanwhile, or
    /// do so at the same moment: that one is it.
    async fn start(&mut self, updated: bool) -> Result<UnixStream> {
        if let Ok(stream) = UnixStream::connect(&self.socket).await {
            return Ok(stream);
        }
        let mut child = start_server(&self.socket, updated)?;
        let deadline = Instant::now() + START;
        let mut ended = None;
        loop {
            match UnixStream::connect(&self.socket).await {
                Ok(stream) => return Ok(stream),
                Err(error) => {
                    if let Ok(Some(status)) = child.try_wait()
                        && ended.get_or_insert_with(Instant::now).elapsed() > OTHER_START
                    {
                        bail!(Stop(format!("The local desktop did not start ({status}).{}", log_tail())));
                    }
                    if Instant::now() > deadline {
                        bail!(Stop(format!("The local desktop did not start: {error}.{}", log_tail())));
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    }
}

/// `zydra --local-server SOCKET` in a session of its own (so also its own
/// process group), SIGHUP ignored (its shells get the default back), stdin,
/// stdout and stderr null: the server writes its own log. Its own session
/// leaves it no controlling terminal, so a terminal that ends every process
/// of its session when its window closes (iTerm2 on macOS) leaves the
/// desktop running, as a closed window must.
fn start_server(socket: &Path, updated: bool) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.arg("--local-server").arg(socket).args(updated.then_some("--updated")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid and signal are async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    Ok(command.spawn()?)
}

/// " Its log says: LINE" from the log's last line, or nothing.
fn log_tail() -> String {
    let path = persist::log_path();
    let Ok(mut file) = fs::File::open(&path) else { return String::new() };
    let length = file.metadata().map_or(0, |metadata| metadata.len());
    let _ = file.seek(SeekFrom::Start(length.saturating_sub(4096)));
    let mut tail = String::new();
    let _ = file.read_to_string(&mut tail);
    match tail.lines().rev().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => format!(" Its log ({}) says: {line}", path.display()),
        None => String::new(),
    }
}

/// Whether the server of `socket` ends by itself within a moment: only one
/// without its shells is waited for.
async fn gone_soon(socket: &Path, pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(1);
    while serves(pid, socket) {
        if !process::KNOWN || Instant::now() > deadline || idle::has_windows(pid) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// SIGTERM to the server, then waits for its process to end. Its socket is
/// left alone: another client may have the new server on it by then, and
/// each connection takes the desktop over.
pub(super) async fn stop_server(socket: &Path, pid: u32) -> Result<()> {
    let Ok(signed) = i32::try_from(pid) else { bail!("bad pid {pid}") };
    // SAFETY: a plain signal to a process that is a server now.
    if !serves(pid, socket) || unsafe { libc::kill(signed, libc::SIGTERM) } != 0 {
        return Ok(());
    }
    let deadline = Instant::now() + STOP;
    while serves(pid, socket) {
        if Instant::now() > deadline {
            bail!(Stop(format!("The local desktop (pid {pid}) did not stop.")));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

impl Transport for LocalTransport {
    async fn open(&mut self, hello: &[u8]) -> Result<Opened> {
        self.close().await;
        let stream = self.connect().await?;
        self.opened = true;
        let (mut read, mut write) = stream.into_split();
        write.write_all(hello).await?;
        let (to_client, rx) = mpsc::channel::<Vec<u8>>(256);
        let (tx, mut from_client) = mpsc::channel::<Vec<u8>>(256);
        // Shared picture areas the last connection passed are not this one's.
        #[cfg(target_os = "linux")]
        crate::shared::clear_inbox();
        self.tasks.push(tokio::spawn(async move {
            let mut buffer = vec![0; READ];
            while let Ok(count) = read_with_fds(&mut read, &mut buffer).await {
                if count == 0 || to_client.send(buffer[..count].to_vec()).await.is_err() {
                    break;
                }
            }
        }));
        self.tasks.push(tokio::spawn(async move {
            while let Some(bytes) = from_client.recv().await {
                if write.write_all(&bytes).await.is_err() {
                    break;
                }
            }
        }));
        Ok(Opened::Protocol { rx, tx, key: None, port: None })
    }

    async fn passthrough(&mut self, _pty: &PtyRequest) -> Result<Passthrough> {
        bail!("the local desktop has no separate terminal session")
    }

    async fn close(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

/// One read from the server; on Linux the descriptors that came with the
/// bytes (shared picture areas, `crate::shared`) go to the inbox before
/// the bytes go on, so a commit naming an area finds it there.
async fn read_with_fds(read: &mut tokio::net::unix::OwnedReadHalf, buffer: &mut [u8]) -> io::Result<usize> {
    #[cfg(target_os = "linux")]
    loop {
        use std::os::fd::AsRawFd;
        read.readable().await?;
        let mut fds = Vec::new();
        let stream: &UnixStream = read.as_ref();
        match stream.try_io(tokio::io::Interest::READABLE, || crate::shared::recv(stream.as_raw_fd(), buffer, &mut fds)) {
            Ok(count) => {
                fds.into_iter().for_each(crate::shared::receive);
                return Ok(count);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        use tokio::io::AsyncReadExt;
        read.read(buffer).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls_names_each_desktop_with_its_windows() {
        let running = vec![
            Running { name: "local".into(), info: Info { pid: 10, version: VERSION.into(), windows: 3 } },
            Running { name: "w".into(), info: Info { pid: 11, version: "0.0.1".into(), windows: 1 } },
        ];
        assert_eq!(list_text(&running, &[]), "local  3 windows  zydra       (pid 10)\nw      1 window   zydra -s w  (pid 11, zydra 0.0.1)\n");
        assert!(list_text(&[], &[]).starts_with("No local desktop is running"));
        // A saved session that does not run comes back when opened.
        let stopped = [Stopped { name: "work".into(), windows: 2 }];
        assert_eq!(list_text(&[], &stopped), "No local desktop is running. zydra starts one.\nSaved, back when opened:\nwork  2 windows  zydra -s work\n");
    }

    #[test]
    fn this_process_is_alive() {
        assert!(alive(std::process::id()));
        assert!(!alive(0x7fff_fff0));
        assert!(!alive(0));
    }
}
