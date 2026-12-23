// SPDX-License-Identifier: AGPL-3.0-only
//! Predictive local echo for the focused terminal pane: a key typed into
//! it is drawn at once, underlined, and the desktop's own screen replaces
//! it a round trip later. The web app's
//! `frontend/src/app/render/predict.ts`, rule for rule.
//!
//! On when the desktop granted `Capability::PREDICT` (the front door
//! passes the offer on per account: `ZYDRA_PREDICT`). Then the desktop
//! acks inputs (`Control::InputAck`) and sends each PTY's line mode.
//!
//! What is predicted, on the cursor's row only:
//! - a printable ASCII key, appended where the row has no text at or right
//!   of the cursor, or inserted mid-line inside what was typed on this row
//!   (the rest of the row moves right, as zle and readline do);
//! - Backspace and Delete inside what was typed on this row, and Left and
//!   Right in a line editor (canonical mode off);
//! - zsh's autosuggestion (one run in colour 8 or dim from the cursor to
//!   the end of the row): a key that matches its next character keeps it,
//!   any other key hides it until the desktop answers. An empty input
//!   box's dim placeholder (Codex) is the same.
//!
//! Programs that draw their own screen (an agent's input box: Claude
//! Code, Codex, OpenCode, Hermes; an editor) are predicted too, by the
//! same epochs: on the alternate screen, with mouse reporting on, or with
//! the cursor hidden (Claude Code hides it, draws an inverse cell as its
//! cursor and parks the hidden one after the typed text). There:
//! - typing stops at a box's right border (a vertical box-drawing glyph
//!   after a blank) and at the column where the program wrapped the typed
//!   line before (learned from a wrong prediction that the program put on
//!   the next row); a line that reached its end in a shown epoch goes on
//!   shown on the next row;
//! - a prediction the program has not drawn yet when the ack comes (a
//!   slow repaint: its cell still blank, the cursor still on the row) is
//!   late, not wrong: it waits until it expires;
//! - the program's inverse cursor cell moves with the predicted cursor
//!   (`render::panes`).
//!
//! Never: with the terminal's echo off in canonical mode (a password-style
//! read), while scrolled back, past the right edge, or for a pane the
//! desktop sends no line mode for (it has no PTY). A program that masks
//! or does not echo what is typed never confirms an epoch, so nothing of
//! it shows.
//!
//! Checking. Every predicted cell remembers the input that wrote it. A
//! cell the desktop already shows the same way is dropped at once. The
//! desktop's ack of input N says every screen change N caused has come: a
//! cell written by input N or earlier that still disagrees, or a visible
//! cursor that is not where the predictions put it, drops every
//! prediction.
//!
//! Epochs (mosh's rule). Predictions come in epochs, and a new epoch is
//! tentative: kept but not drawn until the desktop shows one of its
//! appended characters (a space proves nothing: it looks like a blank), or
//! acks one of its predictions as right. Enter, Tab, Escape, Up, Down,
//! chords and anything refused start a new epoch, and nothing more is
//! predicted until the older predictions are settled and the desktop has
//! acked the refused input: until then its cursor does not show it, and a
//! key predicted from that cursor lands in the wrong column (at a long
//! round trip the desktop's echo of the earlier input can even seem to
//! confirm it).

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use zydra_proto::input::{Key, KeyAction, mods};
use zydra_proto::mirror::PaneMirror;
use zydra_proto::{Color, Row, Style, attrs};

/// Without acks, a prediction the desktop leaves unanswered this long (or
/// 4 smoothed echo times) is dropped.
const MIN_EXPIRE: Duration = Duration::from_millis(800);
const MAX_EXPIRE: Duration = Duration::from_millis(3000);
/// With acks, one is late after this long: the predictions drop.
const ACK_LATE: Duration = Duration::from_millis(5000);
/// Keys that only modify others.
const MODIFIERS: [&str; 10] = ["Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock", "Fn", "OS", "Hyper", "Super"];

/// What the predictor reads of a pane: its mirror, and whether the pane
/// shows its live screen (not scrolled back).
#[derive(Clone, Copy)]
pub struct PaneView<'a> {
    pub state: &'a PaneMirror,
    pub live: bool,
}

/// One cell to draw: stable row index, column, the character (" " hides
/// what the desktop shows there).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PredictedCell {
    pub index: u64,
    pub col: u16,
    pub text: String,
}

#[derive(Debug)]
struct Pending {
    /// The connection's count of `Key` and `Text` inputs once this key went.
    seq: u64,
    epoch: u64,
    at: Instant,
    /// An appended character into a blank cell: the desktop showing it
    /// there confirms its epoch.
    append: Option<(u16, String)>,
}

#[derive(Clone, Debug)]
struct Cell {
    text: String,
    seq: u64,
}

#[derive(Debug, Default)]
pub struct Predictor {
    /// Whether the desktop acks inputs: mid-line edits, Backspace and
    /// arrows need them.
    pub acks: bool,
    pending: VecDeque<Pending>,
    /// Predicted cells of row `index`, by column.
    cells: BTreeMap<u16, Cell>,
    index: Option<u64>,
    /// The predicted cursor column on row `index`, once a prediction moved it.
    cursor: Option<u16>,
    /// The leftmost column typed into on row `index`: Backspace and Left
    /// stop there.
    edit_start: Option<u16>,
    epoch: u64,
    /// The newest epoch the desktop confirmed; its predictions and older
    /// ones draw.
    confirmed: Option<u64>,
    /// A key that is not predicted happened: nothing more until the
    /// pending ones settle.
    blocked: bool,
    acked: u64,
    /// The newest input that went to the desktop without a prediction and
    /// may move its cursor (a refused key, a paste). Until the desktop has
    /// acked it, the cursor the mirror holds is stale and nothing is
    /// predicted from it.
    unsettled: u64,
    /// Smoothed key-to-confirmation time (zero before the first).
    srtt: Duration,
    /// Where a program wrapped the typed line before, at this many
    /// columns: no character is predicted at or past that column.
    edge: Option<(u16, u16)>,
    /// Typing on this row reached its end in a shown epoch: the epoch the
    /// next row starts with is shown at once.
    carry: Option<u64>,
    /// The ack came before the program drew what was predicted: the
    /// predictions wait for their expiry instead of the ack.
    late: bool,
}

/// A screen the program draws itself: the alternate screen, mouse
/// reporting, or a hidden cursor.
pub fn program_drawn(state: &PaneMirror) -> bool {
    state.modes().alt_screen || state.modes().mouse || !state.cursor().visible
}

/// A box's right border: a vertical box-drawing glyph.
fn border(text: &str) -> bool {
    matches!(text, "\u{2502}" | "\u{2503}" | "\u{2551}" | "\u{2506}" | "\u{2507}" | "\u{250A}" | "\u{250B}" | "\u{254E}" | "\u{254F}" | "\u{2595}" | "\u{2590}")
}

/// The cell at `col` of `row`: its grapheme (" " for a blank) and the
/// style of the run it is in (none past the runs).
fn cell_at(row: Option<&Row>, col: u16) -> (&str, Option<&Style>) {
    let Some(row) = row else { return (" ", None) };
    let mut start: u16 = 0;
    for run in &row.runs {
        let end = start.saturating_add(run.cols);
        if col < end {
            let mut at = start;
            for grapheme in run.text.graphemes(true) {
                let cells = match UnicodeWidthStr::width(grapheme) {
                    0 => continue,
                    1 => 1,
                    _ => 2,
                };
                if at + cells > end {
                    break;
                }
                if col < at + cells {
                    return (grapheme, Some(&run.style));
                }
                at += cells;
            }
            return (" ", Some(&run.style));
        }
        start = end;
    }
    (" ", None)
}

/// A cell's text as the predictor compares it: blank is " ".
fn shown_text(text: &str) -> &str {
    if text.trim().is_empty() { " " } else { text }
}

/// True for cells zsh-autosuggestions draws: its default highlight is
/// colour 8; dim counts too.
fn suggestion_style(style: &Style) -> bool {
    style.fg == Color::Indexed(8) || style.attrs & attrs::DIM != 0
}

impl Predictor {
    /// A predictor for a desktop that acks inputs (`acks`) or not.
    pub fn new(acks: bool) -> Self {
        Self { acks, ..Self::default() }
    }

    /// A key went to the desktop for the focused pane as input number
    /// `seq`; true when the drawing changed.
    pub fn key(&mut self, key: &Key, seq: u64, view: Option<PaneView>, now: Instant) -> bool {
        // A release, or a modifier pressed alone (Shift before a capital,
        // sent as a key of its own by the Kitty keyboard protocol), changes
        // nothing on the screen: nothing to predict and nothing refused.
        if key.action == KeyAction::Release || MODIFIERS.contains(&key.key.as_str()) {
            return false;
        }
        let drawn = self.predict_key(key, seq, view, now);
        if self.pending.back().is_none_or(|pending| pending.seq != seq) {
            self.unsettled = seq;
        }
        drawn
    }

    fn predict_key(&mut self, key: &Key, seq: u64, view: Option<PaneView>, now: Instant) -> bool {
        // A key that was not predicted is still on its way: the desktop's
        // cursor does not show it yet (mosh waits for it the same way).
        if self.acks && self.acked < self.unsettled {
            return self.refuse();
        }
        let Some(screen) = view.filter(|view| self.allowed(*view)) else {
            return self.drop();
        };
        let state = screen.state;
        let row = state.top() + u64::from(state.cursor().row);
        if self.pending.is_empty() {
            self.blocked = false;
            if Some(row) != self.index {
                // Typing that reached the end of the row it was shown on
                // goes on, shown, on the next one.
                if self.carry.take().is_some_and(|carried| row == carried + 1) {
                    self.confirmed = Some(self.epoch);
                }
                self.index = Some(row);
                self.edit_start = None;
            }
            self.cells.clear();
            self.cursor = None;
        }
        if self.blocked || Some(row) != self.index {
            return self.refuse();
        }
        let plain = key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0;
        let at = self.cursor.unwrap_or(state.cursor().col);
        let cols = state.size().cols;
        if at >= cols {
            return self.refuse();
        }
        let shown = self.shown_row(screen, cols);
        // The row's text ends at a box's right border (after a blank), or
        // at the row's end.
        let right = (at + 1..cols)
            .rev()
            .find(|col| shown[usize::from(*col)] != " ")
            .filter(|col| border(&shown[usize::from(*col)]) && shown[usize::from(col - 1)] == " ")
            .unwrap_or(cols);
        // The first column no character is predicted at: the row's last
        // two, the border's blank, where the program wrapped before.
        let mut stop = right.saturating_sub(1);
        if let Some((width, col)) = self.edge
            && width == cols
            && program_drawn(state)
        {
            stop = stop.min(col);
        }
        let suggestion = self.suggestion(screen, at, right);
        // Where the typed text ends: the autosuggestion is not text.
        let mut end = if suggestion { at } else { right };
        while end > 0 && shown[usize::from(end - 1)] == " " {
            end -= 1;
        }
        let line_editor = state.line().is_none_or(|line| !line.canonical);
        let char = (plain && key.text.len() == 1 && key.text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))).then(|| key.text.clone());
        let mut append = None;
        if let Some(char) = char {
            if at >= stop {
                let shown_epoch = self.visible(self.epoch);
                self.refuse();
                if shown_epoch && at >= end {
                    self.carry = Some(row);
                }
                return false;
            }
            if at >= end {
                // Appended: past the text, or over the autosuggestion.
                if suggestion && shown[usize::from(at)] != char {
                    for col in at + 1..right {
                        self.add(&shown, col, " ", seq);
                    }
                }
                if shown[usize::from(at)] != char || suggestion {
                    self.cells.insert(at, Cell { text: char.clone(), seq });
                }
                // A space proves nothing when it shows: it looks like the
                // blank it went into.
                if shown[usize::from(at)] == " " && char != " " {
                    append = Some((at, char));
                }
            } else {
                // Inserted mid-line: only inside this row's own typing, with
                // acks to judge it.
                if !self.acks || self.edit_start.is_none_or(|start| at < start) || end >= stop {
                    return self.refuse();
                }
                for col in (at + 1..=end).rev() {
                    let moved = shown[usize::from(col - 1)].clone();
                    self.add(&shown, col, &moved, seq);
                }
                self.add(&shown, at, &char, seq);
            }
            self.cursor = Some(at + 1);
            self.edit_start = Some(self.edit_start.map_or(at, |start| start.min(at)));
        } else if plain && self.acks && (key.key == "Backspace" || key.key == "Delete") {
            let Some(from) = (if key.key == "Backspace" { at.checked_sub(1) } else { Some(at) }) else {
                return self.refuse();
            };
            if self.edit_start.is_none_or(|start| from < start) || from >= end {
                return self.refuse();
            }
            for col in from..end {
                let next = if col + 1 < end { shown[usize::from(col + 1)].clone() } else { " ".to_owned() };
                self.add(&shown, col, &next, seq);
            }
            self.cursor = Some(from);
        } else if plain && self.acks && line_editor && (key.key == "ArrowLeft" || key.key == "ArrowRight") {
            let to = if key.key == "ArrowLeft" { at.checked_sub(1) } else { Some(at + 1) };
            let Some(to) = to.filter(|to| self.edit_start.is_some_and(|start| *to >= start) && *to <= end) else {
                return self.refuse();
            };
            self.cursor = Some(to);
        } else {
            // Enter, Escape, a chord: what comes next is not this line's.
            self.carry = None;
            return self.refuse();
        }
        self.pending.push_back(Pending { seq, epoch: self.epoch, at: now, append });
        true
    }

    /// Text that is not a key (a paste), input number `seq`: nothing about
    /// it is predicted, and nothing more until the desktop acked it.
    pub fn unpredicted(&mut self, seq: u64) {
        self.carry = None;
        self.unsettled = seq;
        self.refuse();
    }

    /// The desktop took `inputs` of the connection's keys and texts.
    pub fn ack(&mut self, inputs: u64) {
        self.acked = self.acked.max(inputs);
    }

    /// The focus moved to another pane: what was predicted goes, the
    /// connection's acks stay.
    pub fn reset_pane(&mut self) {
        self.drop();
        self.index = None;
        self.edit_start = None;
        self.edge = None;
    }

    fn refuse(&mut self) -> bool {
        self.epoch += 1;
        self.blocked = true;
        false
    }

    /// Records `text` at `col` unless the row shows it there already.
    fn add(&mut self, shown: &[String], col: u16, text: &str, seq: u64) {
        if shown[usize::from(col)] != text {
            self.cells.insert(col, Cell { text: text.to_owned(), seq });
        }
    }

    /// Whether this pane may be predicted at all now. A program drawing
    /// its own screen may be: what it does not echo never shows.
    fn allowed(&self, screen: PaneView) -> bool {
        let state = screen.state;
        if !screen.live {
            return false;
        }
        // A desktop that sends line modes sends one for every PTY: none
        // means no PTY, so nothing to predict. Echo off in canonical mode
        // is a password-style read.
        match state.line() {
            None => !self.acks,
            Some(line) => line.echo || !line.canonical,
        }
    }

    /// The row as drawn now: the desktop's characters with the predicted
    /// cells over them.
    fn shown_row(&self, screen: PaneView, cols: u16) -> Vec<String> {
        let row = self.index.and_then(|index| screen.state.row(index));
        (0..cols).map(|col| self.cells.get(&col).map_or_else(|| shown_text(cell_at(row, col).0).to_owned(), |cell| cell.text.clone())).collect()
    }

    /// zsh's autosuggestion from column `at`: every character from there on
    /// in one suggestion-styled run unlike the cell before.
    fn suggestion(&self, screen: PaneView, at: u16, cols: u16) -> bool {
        let row = self.index.and_then(|index| screen.state.row(index));
        let mut style: Option<&Style> = None;
        for col in at..cols {
            if self.cells.contains_key(&col) {
                return false;
            }
            let (text, run) = cell_at(row, col);
            if text.trim().is_empty() {
                continue;
            }
            match run {
                Some(run) if suggestion_style(run) && style.is_none_or(|style| style == run) => style = Some(run),
                _ => return false,
            }
        }
        let Some(style) = style else { return false };
        let before = if at > 0 { cell_at(row, at - 1).1 } else { None };
        before.is_none_or(|before| before != style)
    }

    /// Checks the predictions against the desktop's screen; true when any
    /// was settled.
    pub fn reconcile(&mut self, view: Option<PaneView>, now: Instant) -> bool {
        if self.pending.is_empty() {
            let had = !self.cells.is_empty();
            self.cells.clear();
            self.cursor = None;
            return had;
        }
        let Some(screen) = view.filter(|view| self.allowed(*view)) else {
            self.drop();
            return true;
        };
        let state = screen.state;
        let row = self.index.and_then(|index| state.row(index));
        // Cells the desktop already shows the same way are done; an
        // appended character it shows confirms its epoch.
        self.cells.retain(|col, cell| shown_text(cell_at(row, *col).0) != cell.text);
        for pending in &self.pending {
            if let Some((col, char)) = &pending.append
                && cell_at(row, *col).0 == char
            {
                self.confirmed = Some(self.confirmed.map_or(pending.epoch, |confirmed| confirmed.max(pending.epoch)));
            }
        }
        let cursor_row = state.top() + u64::from(state.cursor().row);
        if self.acks && self.acked > 0 {
            let due = self.pending.iter().take_while(|pending| pending.seq <= self.acked).count();
            if due > 0 {
                let newest = self.pending[due - 1].seq;
                // A program that repaints slower than the ack: its cell is
                // still blank and the cursor still on the row. Late, not
                // wrong.
                let program = program_drawn(state);
                let on_row = Some(cursor_row) == self.index;
                let (mut wrong_cell, mut late, mut wrapped) = (false, false, None::<u16>);
                for (col, cell) in self.cells.iter().filter(|(_, cell)| cell.seq <= newest) {
                    if program && on_row && cell.text != " " && shown_text(cell_at(row, *col).0) == " " {
                        late = true;
                    } else {
                        wrong_cell = true;
                        if cell.text != " " {
                            wrapped = Some(wrapped.map_or(*col, |first| first.min(*col)));
                        }
                    }
                }
                let all = due == self.pending.len();
                let wrong_cursor = all
                    && !late
                    && state.cursor().visible
                    && self.cursor.is_some_and(|col| Some(cursor_row) != self.index || state.cursor().col != col);
                if wrong_cell || wrong_cursor {
                    // The program put the typing on a later row: it wraps
                    // there.
                    if program
                        && let (Some(col), Some(index)) = (wrapped, self.index)
                        && cursor_row > index
                        && self.edit_start.is_some_and(|start| col > start)
                    {
                        self.edge = Some((state.size().cols, col));
                    }
                    self.drop();
                    return true;
                }
                if late {
                    self.late = true;
                    if now.duration_since(self.pending[0].at) > self.expire() {
                        self.drop();
                        return true;
                    }
                    return false;
                }
                self.late = false;
                for pending in self.pending.drain(..due).collect::<Vec<_>>() {
                    self.confirm(&pending, now);
                }
                if self.pending.is_empty() {
                    self.cells.clear();
                    self.cursor = None;
                }
                return true;
            }
            if now.duration_since(self.pending[0].at) > ACK_LATE {
                self.drop();
                return true;
            }
            return false;
        }
        // Without acks: the appended ones the desktop shows are settled in
        // order; the rest wait for their time.
        while let Some(pending) = self.pending.front()
            && let Some((col, char)) = &pending.append
            && cell_at(row, *col).0 == char
        {
            let pending = self.pending.pop_front().expect("a front");
            self.confirm(&pending, now);
        }
        if let Some(first) = self.pending.front() {
            if let Some((col, _)) = &first.append {
                let passed = cursor_row > self.index.unwrap_or(0) || (Some(cursor_row) == self.index && state.cursor().col > *col);
                if passed || !cell_at(row, *col).0.trim().is_empty() {
                    self.drop();
                    return true;
                }
            }
            if now.duration_since(first.at) > self.expire() {
                self.drop();
                return true;
            }
        }
        if self.pending.is_empty() {
            self.cells.clear();
            self.cursor = None;
        }
        false
    }

    fn confirm(&mut self, pending: &Pending, now: Instant) {
        self.confirmed = Some(self.confirmed.map_or(pending.epoch, |confirmed| confirmed.max(pending.epoch)));
        let took = now.duration_since(pending.at);
        self.srtt = if self.srtt.is_zero() { took } else { self.srtt.mul_f64(0.875) + took.mul_f64(0.125) };
    }

    fn visible(&self, epoch: u64) -> bool {
        self.confirmed.is_some_and(|confirmed| epoch <= confirmed)
    }

    /// The cells to draw: those written by predictions of confirmed epochs,
    /// left to right.
    pub fn shown(&self) -> Vec<PredictedCell> {
        let Some(index) = self.index else { return Vec::new() };
        self.cells
            .iter()
            .filter(|(_, cell)| self.pending.iter().any(|pending| pending.seq == cell.seq && self.visible(pending.epoch)))
            .map(|(col, cell)| PredictedCell { index, col: *col, text: cell.text.clone() })
            .collect()
    }

    /// Where the cursor shows instead of the desktop's: stable row index
    /// and column.
    pub fn shown_cursor(&self) -> Option<(u64, u16)> {
        let last = self.pending.back()?;
        if !self.visible(last.epoch) {
            return None;
        }
        Some((self.index?, self.cursor?))
    }

    /// When the predictions need another look without a pane change
    /// (expiry).
    pub fn expires_at(&self) -> Option<Instant> {
        let first = self.pending.front()?;
        Some(first.at + if self.acks && !self.late { ACK_LATE } else { self.expire() })
    }

    fn expire(&self) -> Duration {
        (self.srtt * 4).clamp(MIN_EXPIRE, MAX_EXPIRE)
    }

    /// Drops every prediction and starts a new epoch; true when something
    /// was drawn.
    fn drop(&mut self) -> bool {
        let had = !self.pending.is_empty() || !self.cells.is_empty();
        self.pending.clear();
        self.cells.clear();
        self.cursor = None;
        self.epoch += 1;
        self.blocked = false;
        self.late = false;
        self.carry = None;
        had
    }
}
