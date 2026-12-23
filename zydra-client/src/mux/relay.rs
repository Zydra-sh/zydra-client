// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra relay [-s NAME]`: what `zydra ssh` (`crate::transport::own`) runs
//! on the other machine, over the user's own SSH.
//!
//! It reaches the local desktop called NAME as `LocalTransport` does
//! (`NAME.sock`, starting `zydra --local-server` in a session of its own
//! when nothing listens there), then copies bytes: stdin to the socket,
//! the socket to stdout. Nothing listens on a network: the relay runs as
//! the user who logged in, so the socket's same-user check holds as it
//! does for a local client. When stdin ends (the SSH connection went) the
//! relay closes the socket and exits, and the desktop keeps running for
//! the next `zydra ssh`. When the desktop ends the connection, the relay
//! exits and ssh ends with it.
//!
//! A desktop that runs another version than this relay is not attached to
//! silently: without `--other-version` the relay exits with
//! [`own::RELAY_OTHER_VERSION`] and a last stderr line
//! `own::RELAY_RUNS VERSION`, and the client asks the user (attach anyway,
//! or restart it), as `zydra` asks locally.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use anyhow::Result;

use super::idle;
use super::socket::{self, VERSION};
use super::transport::{LocalTransport, running_info, stop_server};
use crate::cli::OtherVersion;
use crate::transport::{TtyPrompt, own};

/// Why the relay did not connect.
enum Refusal {
    /// The desktop runs this version and the client did not say what to do.
    OtherVersion(String),
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for Refusal {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

pub fn run(name: &str, other: Option<OtherVersion>) -> ExitCode {
    // A desktop this relay starts outlives the SSH login that started it:
    // it takes none of that login's variables, a forwarded agent's socket
    // above all, which would go stale (or stay reachable from the desktop's
    // shells for as long as that login lasts).
    for name in ["SSH_AUTH_SOCK", "SSH_CLIENT", "SSH_CONNECTION", "SSH_TTY", "SSH_ORIGINAL_COMMAND"] {
        // SAFETY: no other thread runs yet in this process.
        unsafe { std::env::remove_var(name) };
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("zydra relay: {error}");
            return ExitCode::FAILURE;
        }
    };
    let stream = match runtime.block_on(connect(name, other)) {
        Ok(stream) => stream,
        Err(Refusal::OtherVersion(version)) => {
            eprintln!("{}{version}", own::RELAY_RUNS);
            return ExitCode::from(own::RELAY_OTHER_VERSION);
        }
        Err(Refusal::Failed(error)) => {
            eprintln!("zydra relay: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    drop(runtime);
    match pipe(stream) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zydra relay: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The desktop's socket, connected; the desktop started first if none runs.
async fn connect(name: &str, other: Option<OtherVersion>) -> Result<UnixStream, Refusal> {
    let socket = socket::path(name);
    let mut updated = false;
    if let Some(info) = running_info(&socket).filter(|info| info.version != VERSION) {
        match other {
            None => return Err(Refusal::OtherVersion(info.version)),
            Some(OtherVersion::Attach) => {}
            Some(OtherVersion::Restart) => {
                stop_server(&socket, info.pid).await?;
                updated = idle::older(&info.version, VERSION);
            }
        }
    }
    // The version was settled above. stdin is the protocol, not a
    // terminal, so the transport's own question is never asked.
    let mut transport = LocalTransport::for_session(name, TtyPrompt::shared());
    transport.updated = updated;
    let stream = transport.connect().await?.into_std().map_err(anyhow::Error::from)?;
    stream.set_nonblocking(false).map_err(anyhow::Error::from)?;
    Ok(stream)
}

/// Copies stdin to the desktop and the desktop to stdout until either
/// ends. stdout is written through its descriptor, not `io::Stdout`'s line
/// buffer, so no byte waits for a newline.
fn pipe(stream: UnixStream) -> io::Result<()> {
    let mut stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let mut to_desktop = stream.try_clone()?;
    let mut from_desktop = stream;
    std::thread::spawn(move || {
        let _ = copy(&mut stdin, &mut to_desktop, UP);
        // The client went: the desktop sees this viewer leave, and the
        // copy below ends.
        let _ = to_desktop.shutdown(Shutdown::Both);
    });
    match copy(&mut from_desktop, &mut stdout, DOWN) {
        Ok(()) => Ok(()),
        // ssh went first: nothing is left to tell.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error),
    }
}

/// Bytes one read takes from the client (input, small) and from the
/// desktop (a full-window picture is megabytes).
const UP: usize = 64 << 10;
const DOWN: usize = 1 << 20;

/// Reads and writes until `from` ends. Not `io::copy`: on Linux it splices
/// between the pipe and the socket, and with splice into the desktop's
/// socket the first bytes (the Hello) sometimes never reached it, and a
/// shut-down socket did not end the splice out of it (tests/relay.rs, run
/// on 2026-12-20).
fn copy(from: &mut impl Read, to: &mut impl Write, size: usize) -> io::Result<()> {
    let mut buffer = vec![0; size];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => to.write_all(&buffer[..count])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}
