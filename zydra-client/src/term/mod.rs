// SPDX-License-Identifier: AGPL-3.0-only
//! Terminal I/O: raw mode and its restore, the stdin reader and the VT
//! input parser on every OS, the capability probe and profile, and the
//! keymap. Self-contained (it uses only `zydra_proto`, crossterm and
//! tokio), so `examples/probe.rs` includes it by path.
//!
//! Start-up order:
//! 1. `probe::preflight_process` refuses a non-terminal or `TERM=dumb`.
//! 2. `raw::Terminal::raw`, `raw::spawn_reader`, `raw::spawn_watchers`,
//!    `Terminal::enter_alternate`.
//! 3. `probe::run` writes the queries and reads replies until DA1 or the
//!    300 ms deadline (2 s at startup while the terminal is silent).
//! 4. `Terminal::enable(Modes::desktop(&capabilities))`, then an
//!    `input::Parser` with `set_kitty_flags`, `set_pixel_mouse` and
//!    `set_option_chords` from the capabilities, fed the probe's leftover
//!    bytes and then every chunk from the reader (`flush` once no byte came
//!    within `Parser::timeout`).
//! 5. `raw::screen(capabilities.cell_pixels)` for `Hello` and on every
//!    resize notification.
//!
//! For a PTY passthrough session `Terminal::passthrough` resets the modes
//! and leaves the alternate screen with raw mode kept; the reader's chunks
//! then go to the PTY channel, and the client probes again afterwards.

pub mod input;
pub mod keymap;
pub mod probe;
pub mod profile;
pub mod raw;
