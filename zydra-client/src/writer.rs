// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's frames go to the terminal from a thread of their own, in
//! order, so the UI never waits for the terminal to read them: a picture's
//! upload can take the terminal tens of milliseconds to read while the next
//! key's echo is ready. Each write's size and time come back for the Kitty
//! presenter's pacing ([`crate::present::Presenter::wrote`]).
//!
//! Anything else that writes to stdout (leaving the alternate screen, a
//! terminal session, the probe) first waits for [`Writer::drain`].

use std::io::{self, Write};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Wakes the UI loop when a frame it held back may go: the writer wrote a
/// frame (the terminal caught up), or the encoder thread finished a picture
/// (`present::kitty`). Without it the next frame waited for a 16 ms timer.
pub static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Default)]
struct State {
    /// Frames sent and not written yet.
    queued: usize,
    /// Writes done since the last [`Writer::wrote`]: bytes and time.
    wrote: Vec<(usize, Duration)>,
    /// A write failed: the terminal is gone.
    failed: Option<io::ErrorKind>,
}

pub struct Writer {
    frames: Sender<Vec<u8>>,
    state: Arc<(Mutex<State>, Condvar)>,
}

impl Writer {
    pub fn new() -> io::Result<Self> {
        let (frames, receive) = channel::<Vec<u8>>();
        let state: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let shared = state.clone();
        std::thread::Builder::new().name("zydra-writer".into()).spawn(move || {
            for bytes in receive {
                let started = Instant::now();
                let mut stdout = io::stdout().lock();
                let result = stdout.write_all(&bytes).and_then(|()| stdout.flush());
                drop(stdout);
                let (lock, written) = &*shared;
                let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                state.queued -= 1;
                state.wrote.push((bytes.len(), started.elapsed()));
                if let Err(error) = result {
                    state.failed.get_or_insert(error.kind());
                }
                written.notify_all();
                drop(state);
                WAKE.notify_one();
            }
        })?;
        Ok(Self { frames, state })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `bytes` for the terminal.
    pub fn send(&self, bytes: Vec<u8>) -> io::Result<()> {
        let mut state = self.lock();
        if let Some(kind) = state.failed {
            return Err(io::Error::new(kind, "the terminal stopped taking output"));
        }
        state.queued += 1;
        drop(state);
        self.frames.send(bytes).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the writer thread ended"))
    }

    /// Frames sent and not written yet.
    pub fn queued(&self) -> usize {
        self.lock().queued
    }

    /// The writes done since the last call: bytes and time each.
    pub fn wrote(&self) -> Vec<(usize, Duration)> {
        std::mem::take(&mut self.lock().wrote)
    }

    /// Waits until every queued frame is written.
    pub fn drain(&self) {
        let (_, written) = &*self.state;
        let mut state = self.lock();
        while state.queued > 0 && state.failed.is_none() {
            state = written.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}
