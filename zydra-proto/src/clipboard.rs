// SPDX-License-Identifier: AGPL-3.0-only
//! Family 5: clipboard writes, server to client.
//!
//! When something the client did on the desktop copies text (a terminal
//! selection, a copy shortcut, a launcher result), or a program in a window
//! the client typed into last writes the clipboard (OSC 52), the server
//! sends that client a `Copy`. It never sends a client another device's
//! copy, and it sends only to clients that advertised
//! [`crate::Capability::CLIPBOARD`]. The client puts the text on its own
//! clipboard; it never types or runs it. Pasting goes the other way: text
//! as `InputEvent::Text` with `paste` set, a picture as
//! `InputEvent::PasteData`.

use alloc::string::String;
use serde::{Deserialize, Serialize};

pub const FAMILY: u8 = 5;
pub const VERSION: u8 = 1;

/// The longest text one `Copy` carries, in bytes. The server sends nothing
/// for a longer copy; a client drops one that is longer.
pub const MAX_TEXT: usize = 1 << 20;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ClipboardMessage {
    /// Put `text` on the client's `target` clipboard, replacing what is
    /// there.
    Copy { target: ClipboardTarget, text: String },
}

/// Which clipboard a copy goes to.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum ClipboardTarget {
    /// The clipboard paste reads (Ctrl+V, Cmd+V).
    Clipboard,
    /// The X11 and Wayland primary selection (middle click). A client
    /// without one ignores the copy.
    Primary,
}

impl ClipboardMessage {
    /// Whether the text is within [`MAX_TEXT`]. Clients drop a copy that
    /// fails this.
    pub fn is_consistent(&self) -> bool {
        match self {
            Self::Copy { text, .. } => text.len() <= MAX_TEXT,
        }
    }
}
