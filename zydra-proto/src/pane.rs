// SPDX-License-Identifier: AGPL-3.0-only
//! Family 2: terminal panes. A snapshot of the visible grid when the pane
//! appears or on resync, deltas after it, and history pages on request.
//!
//! Rows have stable indices: the screen's first row has index `top`, older
//! rows have smaller indices, and an index never names another row later.
//! Screen rows are addressed from 0 at the screen's top.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::{GridSize, Row, Run};

pub const FAMILY: u8 = 2;
pub const VERSION: u8 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Pane {
    Snapshot(PaneSnapshot),
    Delta(PaneDelta),
    /// The answer to a history request.
    History(HistoryPage),
}

impl Pane {
    pub fn pane(&self) -> u32 {
        match self {
            Self::Snapshot(snapshot) => snapshot.pane,
            Self::Delta(delta) => delta.pane,
            Self::History(page) => page.pane,
        }
    }

    pub fn revision(&self) -> u64 {
        match self {
            Self::Snapshot(snapshot) => snapshot.revision,
            Self::Delta(delta) => delta.revision,
            Self::History(page) => page.revision,
        }
    }
}

/// Everything about one pane. It replaces what the client held for it,
/// cached history included.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PaneSnapshot {
    /// The handle from the window's `Content::Cells`.
    pub pane: u32,
    pub revision: u64,
    pub size: GridSize,
    /// Stable index of the screen's first row.
    pub top: u64,
    /// History rows kept above the screen: indices `top - history` to
    /// `top - 1` can be requested.
    pub history: u32,
    /// Screen rows from the top. Missing rows at the bottom are blank.
    pub rows: Vec<Row>,
    pub cursor: Cursor,
    pub selection: Option<Selection>,
    /// Hyperlinks the rows refer to.
    pub links: Vec<Hyperlink>,
    /// OSC 133 marks, oldest first.
    pub marks: Vec<Mark>,
    pub modes: Modes,
    /// The shell's working directory (OSC 7).
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PaneDelta {
    pub pane: u32,
    pub revision: u64,
    pub ops: Vec<PaneOp>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PaneOp {
    /// The grid changed size. Rows and columns outside it are dropped, new
    /// ones are blank; their content follows as `Rows`.
    Resize(GridSize),
    /// Replace whole screen rows from row `first`.
    Rows { first: u16, rows: Vec<Row> },
    /// Replace cells of one screen row from column `col`; cells after the
    /// runs keep their content.
    Cells { row: u16, col: u16, runs: Vec<Run> },
    /// Screen rows `top` to `bottom - 1` move up by `lines` (down when
    /// negative); vacated rows are blank. With `history`, the rows that
    /// leave the top join the history: `top` of the pane and its history
    /// count grow by `lines`.
    Scroll { top: u16, bottom: u16, lines: i16, history: bool },
    Cursor(Cursor),
    Selection(Option<Selection>),
    /// Add a link to the table, or replace the one with the same id.
    Link(Hyperlink),
    DropLink(u32),
    Mark(Mark),
    /// The history now holds this many rows (trimmed or cleared). Cached
    /// rows above it are gone.
    History(u32),
    Modes(Modes),
    Cwd(Option<String>),
    /// How the pane's PTY treats typed input, only to a client granted
    /// [`crate::control::Capability::PREDICT`] and only for a pane with a
    /// PTY. Sent in the delta after each snapshot of the pane (or the
    /// first delta after it) and whenever it changes; a snapshot clears
    /// what the client knew.
    Line(LineMode),
}

/// History rows, oldest first, covering indices `start` to
/// `start + rows.len() - 1`. The page may be shorter than requested so it
/// fits in a frame; the client asks again for the rest. Rows are gone only
/// when they lie before `first_existing`, never because the page left them
/// out.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HistoryPage {
    pub pane: u32,
    /// The pane revision the rows belong to.
    pub revision: u64,
    /// Stable index of the first row. Later than requested only when the
    /// requested rows before it no longer exist.
    pub start: u64,
    /// Stable index of the oldest row the history still holds; rows before
    /// it are gone.
    pub first_existing: u64,
    pub rows: Vec<Row>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    /// Screen row and column.
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
    pub blink: bool,
    pub visible: bool,
}

/// DECSCUSR shapes; `Default` is the client's choice.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum CursorShape {
    #[default]
    Default,
    Block,
    Underline,
    Bar,
}

/// A cell by stable row index.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CellPos {
    pub row: u64,
    pub col: u16,
}

/// From `start` to `end` inclusive, in reading order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub start: CellPos,
    pub end: CellPos,
    /// A block selection: the columns between start and end on every row.
    pub rectangular: bool,
}

/// An OSC 8 hyperlink. Ids start at 1; runs with `link` 0 have none.
///
/// The URI is untrusted: any program in the guest can print one. Clients
/// open only http, https and mailto links (see [`Hyperlink::is_safe_scheme`])
/// and show anything else as text. They never insert it as raw HTML or run
/// it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Hyperlink {
    pub id: u32,
    pub uri: String,
}

impl Hyperlink {
    /// Schemes a client may open, compared without case.
    pub const SAFE_SCHEMES: &[&str] = &["http", "https", "mailto"];

    /// Whether the URI may be opened: its scheme is in [`Self::SAFE_SCHEMES`]
    /// and it holds no control characters. The scheme must start the URI,
    /// with no whitespace in front, and consist of the characters RFC 3986
    /// allows, so a URL parser that strips tabs, newlines or leading spaces
    /// cannot read another scheme from it.
    pub fn is_safe_scheme(&self) -> bool {
        let Some((scheme, _)) = self.uri.split_once(':') else {
            return false;
        };
        let well_formed = scheme.bytes().next().is_some_and(|byte| byte.is_ascii_alphabetic())
            && scheme.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'));
        well_formed
            && !self.uri.chars().any(char::is_control)
            && Self::SAFE_SCHEMES.iter().any(|safe| scheme.eq_ignore_ascii_case(safe))
    }
}

/// An OSC 133 shell integration mark on a stable row.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub row: u64,
    pub kind: MarkKind,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum MarkKind {
    /// OSC 133 A: a prompt starts.
    Prompt,
    /// OSC 133 C: the command line started running.
    Command { command: String },
    /// OSC 133 D: the command finished.
    Finished { exit_code: i32 },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Modes {
    /// The program reads the mouse, so pointer input goes to it rather
    /// than selecting text.
    pub mouse: bool,
    /// The alternate screen is shown; it has no history.
    pub alt_screen: bool,
    /// The program asked for bracketed paste.
    pub bracketed_paste: bool,
}

/// The termios `ECHO` and `ICANON` bits of a pane's PTY. Echo off with
/// canonical on is a password-style read (sudo, ssh, `read -s`): a client
/// never predicts there. Echo off with canonical off is a program that
/// echoes by itself (zsh, readline, full-screen programs). Echo on with
/// canonical on is the kernel echoing a plain line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LineMode {
    pub echo: bool,
    pub canonical: bool,
}
