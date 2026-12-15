// SPDX-License-Identifier: AGPL-3.0-only
//! PTY passthrough: an ordinary terminal session whose bytes go both ways
//! untouched, exactly like `ssh zydra.sh`. The client opens one only when
//! the user asked for it.
//!
//! The channels are tokio channels, so the UI thread uses their blocking
//! calls (`blocking_send`, `blocking_recv`) and the network thread awaits.

use std::io::{Read, Write};
use std::process::Child;

use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use tokio::sync::mpsc;

/// The terminal's size for the remote PTY.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PtySize {
    pub cols: u32,
    pub rows: u32,
    /// Pixels, 0 when unknown.
    pub width: u32,
    pub height: u32,
}

/// What a PTY channel asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PtyRequest {
    /// `TERM` of the user's terminal.
    pub term: String,
    pub size: PtySize,
    /// Sign with this key alone instead of the key order (the demo and
    /// `zydra login`, `crate::login`).
    pub sign: Option<SignAs>,
}

/// One key file to sign the terminal session's connection with, and the
/// user name to sign in as (`key-<code>` for `zydra login`; the usual one
/// when `None`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignAs {
    pub key: std::path::PathBuf,
    pub user: Option<String>,
}

/// Output of the remote session.
#[derive(Debug, Eq, PartialEq)]
pub enum PtyOutput {
    /// Bytes for the terminal, stdout and stderr in arrival order.
    Data(Vec<u8>),
    /// The session ended, with the remote exit status if it sent one. The
    /// last message.
    Ended { status: Option<u32> },
}

/// An open passthrough session. Dropping `stdin` ends it from this side.
pub struct Passthrough {
    pub stdin: mpsc::Sender<Vec<u8>>,
    pub output: mpsc::Receiver<PtyOutput>,
    pub resize: mpsc::Sender<PtySize>,
}

const QUEUE: usize = 64;

/// Pumps a PTY channel that already has its shell.
pub(super) fn over_channel(channel: Channel<Msg>) -> Passthrough {
    let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    let (output_tx, output_rx) = mpsc::channel(QUEUE);
    let (resize_tx, mut resize_rx) = mpsc::channel::<PtySize>(4);
    let (mut read, write) = channel.split();
    tokio::spawn(async move {
        let mut status = None;
        loop {
            match read.wait().await {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    if output_tx.send(PtyOutput::Data(data.to_vec())).await.is_err() {
                        break;
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            }
        }
        let _ = output_tx.send(PtyOutput::Ended { status }).await;
    });
    tokio::spawn(async move {
        let mut resizes_open = true;
        loop {
            tokio::select! {
                bytes = stdin_rx.recv() => match bytes {
                    Some(bytes) => {
                        if write.data_bytes(bytes).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        let _ = write.eof().await;
                        let _ = write.close().await;
                        break;
                    }
                },
                size = resize_rx.recv(), if resizes_open => match size {
                    Some(size) => {
                        let _ = write.window_change(size.cols, size.rows, size.width, size.height).await;
                    }
                    None => resizes_open = false,
                },
            }
        }
    });
    Passthrough { stdin: stdin_tx, output: output_rx, resize: resize_tx }
}

/// Pumps a child process (`ssh -tt`) through pipes. A pipe carries no
/// size, so resizes cannot reach the remote PTY in this mode; they are
/// logged once.
pub(super) fn over_process(mut child: Child) -> Passthrough {
    let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    let (output_tx, output_rx) = mpsc::channel(QUEUE);
    let (resize_tx, mut resize_rx) = mpsc::channel::<PtySize>(4);
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    std::thread::spawn(move || {
        while let Some(bytes) = stdin_rx.blocking_recv() {
            if stdin.write_all(&bytes).and_then(|()| stdin.flush()).is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        if resize_rx.recv().await.is_some() {
            crate::session::log("--ssh-program passthrough: the remote terminal keeps its first size");
        }
        while resize_rx.recv().await.is_some() {}
    });
    let stderr_tx = output_tx.clone();
    let stderr_thread = std::thread::spawn(move || pipe(stderr, &stderr_tx));
    std::thread::spawn(move || {
        pipe(stdout, &output_tx);
        let _ = stderr_thread.join();
        let status = child.wait().ok().and_then(|status| status.code()).and_then(|code| u32::try_from(code).ok());
        let _ = output_tx.blocking_send(PtyOutput::Ended { status });
    });
    Passthrough { stdin: stdin_tx, output: output_rx, resize: resize_tx }
}

fn pipe(mut from: impl Read, to: &mpsc::Sender<PtyOutput>) {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                if to.blocking_send(PtyOutput::Data(buffer[..read].to_vec())).is_err() {
                    return;
                }
            }
        }
    }
}
