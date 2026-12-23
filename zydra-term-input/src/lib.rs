// SPDX-License-Identifier: AGPL-3.0-only
//! What a terminal desktop sends the program in a window, and which keys
//! are the desktop's own; shared by the guest desktop and the native
//! client's local desktop (`zydra --local-server`), so both encode every
//! key the same way and bind the same chords.
//!
//! - [`encode`]: keys (the Kitty keyboard protocol when the program asked
//!   for it, else xterm bytes), mouse and scroll reports, bracketed paste,
//!   focus events, appended to the caller's buffer.
//! - [`chord`]: the key chords a binding can name, read from terminal bytes
//!   or from a protocol key.
//! - [`keymap`]: Zydra's commands, their default chords and the user's
//!   overrides.
//!
//! Everything here moved out of the guest unchanged in behaviour;
//! what a program reads directly from its PTY, where the guest
//! leaves it to its desktop, is `encode::key` (a lone ESC, SS3 arrows, the
//! application keypad, the rest of the Ctrl table).
#![no_std]

extern crate alloc;

pub mod chord;
pub mod encode;
pub mod hot_corner;
pub mod keymap;

pub use encode::{Keyboard, Modes, Mouse, desktop_key, focus, key, paste, pointer, scroll};
