// SPDX-License-Identifier: AGPL-3.0-only
//! The window's clipboard, on a thread of its own: reading it waits for
//! the program that holds it. Copies go through [`Clipboard`], as the
//! terminal client's do; pastes come back over a channel, and the loop is
//! woken for them.

use std::sync::mpsc::{Receiver, Sender, channel};

use zydra_proto::ClipboardTarget;

use crate::local::clipboard::Clipboard;

/// What the pointer or a key asked of the clipboard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Ask {
    Copy(ClipboardTarget, String),
    Paste(ClipboardTarget),
}

pub struct Clip {
    asks: Sender<Ask>,
    pasted: Receiver<String>,
}

impl Clip {
    /// `wake` runs after each paste that arrived.
    pub fn start(wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (asks, asked) = channel();
        let (arrived, pasted) = channel();
        std::thread::Builder::new().name("zydra-clipboard".into()).spawn(move || {
            let mut clipboard = Clipboard::new(false);
            for ask in asked {
                match ask {
                    Ask::Copy(target, text) => {
                        clipboard.copy(target, &text, &mut Vec::new());
                    }
                    Ask::Paste(target) => {
                        if let Some(text) = clipboard.paste(target) {
                            if arrived.send(text).is_err() {
                                return;
                            }
                            wake();
                        }
                    }
                }
            }
        })?;
        Ok(Self { asks, pasted })
    }

    pub fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }

    /// The next paste that arrived.
    pub fn pasted(&self) -> Option<String> {
        self.pasted.try_recv().ok()
    }
}
