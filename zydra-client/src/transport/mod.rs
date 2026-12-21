// SPDX-License-Identifier: AGPL-3.0-only
//! How the client reaches the server.
//!
//! [`Transport::open`] sends the Hello and returns either the protocol
//! byte stream or the server's refusal. A refusal is shown to the user
//! (its hint as [`CellText`], never written into the protocol stream) and
//! never opens a terminal session by itself: [`Transport::passthrough`]
//! runs only when the user asks.
//!
//! Two implementations for the cloud: [`ssh::SshTransport`] (built in,
//! russh) and [`system_ssh::SystemSshTransport`] (`--ssh-program`, OpenSSH
//! over pipes); [`own::OwnTransport`] (`zydra ssh`, OpenSSH running
//! `zydra relay`) for a machine of the user's own; the local desktop's
//! socket (`crate::mux::LocalTransport`). A QUIC transport plugs in behind
//! the same trait later.

pub mod keys;
pub mod known_hosts;
pub mod own;
pub mod passthrough;
pub mod ssh;
pub mod system_ssh;

use std::fmt;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::sync::mpsc;

pub use passthrough::{Passthrough, PtyOutput, PtyRequest, PtySize, SignAs};

use crate::cli::Args;
use crate::config::{Dirs, Environment, HostConfig};
use crate::frame::CellText;

/// What [`Transport::open`] reached.
pub enum Opened {
    /// The protocol started: the server's bytes arrive on `rx` in chunks
    /// of any size, the client's frames go out on `tx`. `key` and `port`
    /// say what opened it (the built-in client only), for the client to
    /// remember once the Welcome arrives.
    Protocol { rx: mpsc::Receiver<Vec<u8>>, tx: mpsc::Sender<Vec<u8>>, key: Option<String>, port: Option<u16> },
    /// Every key tried was refused: the last refusal's stderr and exit
    /// status. The refused channel has closed.
    Refused { hint: CellText, status: Option<u32> },
    /// No key to offer at all (a first run without one).
    NoKey,
}

impl fmt::Debug for Opened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol { key, port, .. } => f.debug_struct("Protocol").field("key", key).field("port", port).finish_non_exhaustive(),
            Self::Refused { hint, status } => f.debug_struct("Refused").field("hint", hint).field("status", status).finish(),
            Self::NoKey => f.write_str("NoKey"),
        }
    }
}

/// An error that must not be retried: the user has to act (a host key
/// mismatch, an unknown host refused).
#[derive(Debug)]
pub struct Stop(pub String);

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stop {}

#[allow(async_fn_in_trait)]
pub trait Transport {
    /// Connects, opens the `zydra` subsystem and sends `hello` (one frame,
    /// [`zydra_proto::client::Session::encode`]'s Hello). Ends the previous
    /// connection first.
    async fn open(&mut self, hello: &[u8]) -> Result<Opened>;

    /// Opens a PTY session with a shell, only when the user asked for it:
    /// on the refused connection once its channel has closed, else on a new
    /// one signed with the same key.
    async fn passthrough(&mut self, pty: &PtyRequest) -> Result<Passthrough>;

    /// Ends the current connection.
    async fn close(&mut self);
}

/// The questions a connection may need to ask.
pub trait Prompt: Send {
    /// Whether there is a terminal to ask on.
    fn interactive(&self) -> bool;
    /// The passphrase of `key`, `None` when the user gave none or there is
    /// no terminal.
    fn passphrase(&mut self, key: &Path) -> Option<String>;
    /// Shows `question` and returns true only for a typed `yes`.
    fn confirm(&mut self, question: &str) -> bool;
    /// A line for the user.
    fn notice(&mut self, line: &str);
    /// Shows `question` and returns the first of `keys` pressed (`\r` for
    /// Enter), `None` when the user left (Esc) or there is no terminal.
    fn choose(&mut self, question: &str, keys: &str) -> Option<char> {
        let _ = (question, keys);
        None
    }
}

pub type SharedPrompt = Arc<Mutex<dyn Prompt>>;

/// Asks on the process's own stdin and stderr, before the UI owns the
/// terminal (`--dump`, and the first connection). The app passes its own
/// [`Prompt`] once its stdin reader runs.
pub struct TtyPrompt;

impl TtyPrompt {
    pub fn shared() -> SharedPrompt {
        Arc::new(Mutex::new(Self))
    }
}

impl Prompt for TtyPrompt {
    fn interactive(&self) -> bool {
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }

    fn passphrase(&mut self, key: &Path) -> Option<String> {
        if !self.interactive() {
            return None;
        }
        eprint!("Passphrase for {}: ", key.display());
        let _ = std::io::stderr().flush();
        // Raw mode: no echo, and the bytes come one by one.
        crossterm::terminal::enable_raw_mode().ok()?;
        let mut passphrase = Vec::new();
        let mut answered = false;
        let mut stdin = std::io::stdin().lock();
        let mut byte = [0u8; 1];
        while stdin.read(&mut byte).ok() == Some(1) {
            match byte[0] {
                b'\r' | b'\n' => {
                    answered = true;
                    break;
                }
                0x03 | 0x04 | 0x1b => break,
                0x08 | 0x7f => {
                    // Back over one UTF-8 character.
                    while passphrase.pop().is_some_and(|last| last & 0xc0 == 0x80) {}
                }
                other => passphrase.push(other),
            }
        }
        let _ = crossterm::terminal::disable_raw_mode();
        eprintln!();
        answered.then(|| String::from_utf8(passphrase).ok()).flatten().filter(|passphrase| !passphrase.is_empty())
    }

    fn confirm(&mut self, question: &str) -> bool {
        if !self.interactive() {
            return false;
        }
        eprint!("{question}");
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer).is_ok() && answer.trim().eq_ignore_ascii_case("yes")
    }

    fn notice(&mut self, line: &str) {
        eprintln!("{line}");
    }

    fn choose(&mut self, question: &str, keys: &str) -> Option<char> {
        if !self.interactive() {
            return None;
        }
        eprintln!("{question}");
        crossterm::terminal::enable_raw_mode().ok()?;
        let mut stdin = std::io::stdin().lock();
        let mut byte = [0u8; 1];
        let mut chosen = None;
        while stdin.read(&mut byte).ok() == Some(1) {
            let char = if byte[0] == b'\n' { '\r' } else { char::from(byte[0]) };
            if keys.contains(char) {
                chosen = Some(char);
                break;
            }
            if matches!(byte[0], 0x03 | 0x04 | 0x1b) {
                break;
            }
        }
        let _ = crossterm::terminal::disable_raw_mode();
        chosen
    }
}

/// A user name that is a share code (`pass-`) or an SSH key code (`key-`):
/// it opens a terminal session, never the desktop.
pub fn is_code_user(user: &str) -> bool {
    user.starts_with("pass-") || user.starts_with("key-")
}

/// The built-in client, OpenSSH, OpenSSH to `zydra relay`, or the local
/// desktop.
pub enum AnyTransport {
    Ssh(ssh::SshTransport),
    System(system_ssh::SystemSshTransport),
    Own(own::OwnTransport),
    #[cfg(all(unix, feature = "local"))]
    Local(crate::mux::LocalTransport),
}

impl Transport for AnyTransport {
    async fn open(&mut self, hello: &[u8]) -> Result<Opened> {
        match self {
            Self::Ssh(transport) => transport.open(hello).await,
            Self::System(transport) => transport.open(hello).await,
            Self::Own(transport) => transport.open(hello).await,
            #[cfg(all(unix, feature = "local"))]
            Self::Local(transport) => transport.open(hello).await,
        }
    }

    async fn passthrough(&mut self, pty: &PtyRequest) -> Result<Passthrough> {
        match self {
            Self::Ssh(transport) => transport.passthrough(pty).await,
            Self::System(transport) => transport.passthrough(pty).await,
            Self::Own(transport) => transport.passthrough(pty).await,
            #[cfg(all(unix, feature = "local"))]
            Self::Local(transport) => transport.passthrough(pty).await,
        }
    }

    async fn close(&mut self) {
        match self {
            Self::Ssh(transport) => transport.close().await,
            Self::System(transport) => transport.close().await,
            Self::Own(transport) => transport.close().await,
            #[cfg(all(unix, feature = "local"))]
            Self::Local(transport) => transport.close().await,
        }
    }
}

/// Where the client connects, and how, from the command line, the SSH
/// config and the config directory.
pub struct Plan {
    pub transport: AnyTransport,
    /// The logical host, the key of what is remembered.
    pub logical: String,
    pub user: String,
    pub dirs: Option<Dirs>,
}

/// The user name when neither `--host USER@` nor `User` gives one. The
/// front door maps keys, not names, so it carries nothing about the user.
pub const DEFAULT_USER: &str = "zydra";

pub fn plan(args: &Args, prompt: SharedPrompt) -> Result<Plan> {
    let dirs = Dirs::locate();
    if let crate::cli::Target::Local(name) = &args.target {
        #[cfg(all(unix, feature = "local"))]
        {
            let transport = crate::mux::LocalTransport::for_session(name, prompt);
            return Ok(Plan { transport: AnyTransport::Local(transport), logical: format!("local:{name}"), user: "local".into(), dirs });
        }
        #[cfg(not(all(unix, feature = "local")))]
        anyhow::bail!("this zydra is built without the local desktop ({name})");
    }
    if let crate::cli::Target::Ssh(remote) = &args.target {
        let transport = own::OwnTransport::new(args, remote, prompt)?;
        let user = args.user.clone().unwrap_or_default();
        return Ok(Plan { transport: AnyTransport::Own(transport), logical: format!("ssh:{}", args.destination()), user, dirs });
    }
    let env = Environment::current();
    let (config, log) = match &env {
        Some(env) if args.ssh_program.is_none() => HostConfig::load(&args.host, env),
        _ => (HostConfig::default(), Vec::new()),
    };
    for line in log {
        crate::session::log(line);
    }
    let user = args.user.clone().or_else(|| config.user.clone()).unwrap_or_else(|| DEFAULT_USER.into());
    if let Some(program) = &args.ssh_program {
        let transport = system_ssh::SystemSshTransport::new(program.clone(), args);
        return Ok(Plan { transport: AnyTransport::System(transport), logical: args.host.clone(), user, dirs });
    }
    let host_name = config.host_name.clone().unwrap_or_else(|| args.host.clone());
    let port = args.port.or(config.port).unwrap_or(22);
    let fallback = Some(args.fallback_port).filter(|fallback| *fallback != port);
    let mut files: Vec<PathBuf> = args.known_hosts.iter().cloned().collect();
    let ssh_dir = env.as_ref().map(Environment::ssh_dir);
    files.extend(ssh_dir.iter().map(|dir| dir.join("known_hosts")));
    files.extend(dirs.as_ref().map(Dirs::known_hosts));
    let host_keys = known_hosts::HostKeys {
        logical: args.host.clone(),
        host_name,
        files,
        learn_to: dirs.as_ref().map(Dirs::known_hosts),
    };
    let options = ssh::SshOptions {
        host_keys,
        user: user.clone(),
        port,
        fallback,
        explicit_port: args.port.is_some(),
        identity: args.identity.clone(),
        config_files: config.identity_files.clone(),
        default_files: ssh_dir.iter().flat_map(|dir| keys::DEFAULT_FILES.map(|name| dir.join(name))).collect(),
        identities_only: config.identities_only.unwrap_or(false),
        agent: config.identity_agent.clone(),
        dirs: dirs.clone(),
    };
    Ok(Plan { transport: AnyTransport::Ssh(ssh::SshTransport::new(options, prompt)), logical: args.host.clone(), user, dirs })
}
