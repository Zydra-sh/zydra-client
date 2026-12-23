// SPDX-License-Identifier: AGPL-3.0-only
//! What a screen shows of the chat: a terminal, or a client's connection.
//! A desktop composes a frame long before it is seen, up to seconds on a slow
//! link, so the gate hears of a frame only when its screen confirmed it, and
//! a click is looked up in the frame it was made on.
//!
//! The confirmation comes in the same stream as the keys: one pressed before
//! a frame was there is read before it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use zydra_proto::Rect;
use zydra_proto::scene::HitTarget;

use crate::Drawn;
use crate::gate::{Gate, Seen};

/// A terminal that answers nothing, not even the questions it was asked when
/// it came ([`Output::asked`]), is taken to show a frame after this. Any
/// other screen is waited for as long as it takes.
const SILENT: Duration = Duration::from_secs(10);

/// Frames on their way, at most: what an older one showed counts as unread.
const FRAMES: usize = 64;

/// A panel of a frame: where it is, its targets, and the rows of requests
/// that show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    panel: u32,
    rect: Rect,
    targets: Vec<HitTarget>,
    seen: Vec<Seen>,
    gate: Gate,
}

impl Sheet {
    /// A panel its screen lays out itself, with all of request `open`.
    pub(crate) fn whole(panel: u32, gate: &Gate, open: Option<crate::gate::Ticket>) -> Self {
        let seen = open.map(|ticket| Seen { key: ticket.key(), width: u16::MAX, rows: 1, from: 0, to: 1, ..Seen::default() }).into_iter().collect();
        Self { panel, seen, gate: gate.clone(), ..Self::default() }
    }
}

impl Drawn {
    /// This panel as a frame shows it with `over` drawn on top of it: rows
    /// those rects touch aren't seen.
    pub fn sheet(&self, over: &[Rect]) -> Sheet {
        let mut seen = Vec::new();
        for part in &self.seen {
            let (left, top) = (self.rect.left + i32::from(part.left), self.rect.top + i32::from(part.top));
            let right = left + i32::from(part.width);
            let covered = |row: u32| {
                let y = top + (row - part.from) as i32;
                over.iter().any(|over| over.left < right && left < over.left + i32::from(over.width) && (over.top..over.top + i32::from(over.height)).contains(&y))
            };
            let mut from = part.from;
            for row in part.from..=part.to {
                if row == part.to || covered(row) {
                    if from < row {
                        seen.push(Seen { from, to: row, ..*part });
                    }
                    from = row + 1;
                }
            }
        }
        Sheet { panel: self.id, rect: self.rect, targets: self.targets.clone(), seen, gate: self.gate.clone() }
    }
}

/// One screen: the frames on their way to it, and the one it shows.
#[derive(Debug, Default)]
pub struct Output {
    viewer: u32,
    last: u64,
    sent: VecDeque<(u64, Instant, Vec<Sheet>)>,
    shown: Vec<Sheet>,
    /// It answered something: a frame, or what it was asked when it came.
    answered: bool,
    /// A terminal that answered nothing so far.
    silent: bool,
    /// The last frame it is only taken to show, and since when.
    believed: Option<(u64, Instant)>,
}

impl Output {
    pub fn new(viewer: u32) -> Self {
        Self { viewer, ..Self::default() }
    }

    /// Frame `id`, higher than the last, went out with `sheets`, back to
    /// front.
    pub fn sent(&mut self, id: u64, sheets: Vec<Sheet>, now: Instant) {
        self.last = id;
        if sheets.is_empty() && self.shown.is_empty() && self.sent.is_empty() {
            return;
        }
        if self.sent.len() == FRAMES {
            self.sent.pop_front();
        }
        self.sent.push_back((id, now, sheets));
    }

    /// `sheets` look as the last frame does, so none went out for them.
    pub fn same(&mut self, sheets: Vec<Sheet>) {
        match self.sent.back_mut() {
            Some((id, _, last)) => {
                *last = sheets.clone();
                // Taken to show the frame, it shows it as it is now.
                if self.believed.is_some_and(|(believed, _)| believed == *id) {
                    self.show(sheets);
                }
            }
            None => self.show(sheets),
        }
    }

    /// The id for a frame of `sheets`, for a desktop whose frames have none:
    /// `None` when the last one sent has them already.
    pub fn next(&mut self, sheets: Vec<Sheet>, now: Instant) -> Option<u64> {
        if *self.sent.back().map_or(&self.shown, |(_, _, sheets)| sheets) == sheets {
            return None;
        }
        let id = self.last + 1;
        self.sent(id, sheets, now);
        Some(id)
    }

    /// The frames on their way may never arrive (dropped for newer ones).
    pub fn lost(&mut self) {
        self.sent.clear();
    }

    /// The screen confirmed frame `id`, and so every one before it.
    pub fn arrived(&mut self, id: u64) {
        self.answers();
        while self.sent.front().is_some_and(|(sent, ..)| *sent <= id) {
            if let Some((_, _, sheets)) = self.sent.pop_front() {
                self.show(sheets);
            }
        }
    }

    /// Whether the terminal answered what it was asked when it came. Only one
    /// that didn't is ever taken to show a frame it hasn't confirmed.
    pub fn asked(&mut self, answered: bool) {
        if answered {
            self.answers();
        } else if !self.answered {
            self.silent = true;
        }
    }

    /// The screen answers: what it was only taken to show it has to confirm.
    fn answers(&mut self) {
        self.silent = false;
        self.answered = true;
        if self.believed.take().is_some() {
            self.shown.drain(..).for_each(|sheet| sheet.gate.left(self.viewer));
        }
    }

    /// Whether input that came at `at` was made before the frame this screen
    /// is only taken to show: it can't be about it.
    pub fn waited(&self, at: Instant) -> bool {
        self.believed.is_some_and(|(_, since)| at <= since)
    }

    fn show(&mut self, sheets: Vec<Sheet>) {
        for gone in self.shown.iter().filter(|old| !sheets.iter().any(|new| new.panel == old.panel && new.gate.is(&old.gate))) {
            gone.gate.frame(self.viewer, gone.panel, &[]);
        }
        for sheet in &sheets {
            sheet.gate.frame(self.viewer, sheet.panel, &sheet.seen);
        }
        self.shown = sheets;
    }

    /// The next frame a silent terminal is taken to show, and when.
    fn next_believed(&self) -> Option<(usize, Instant)> {
        let after = self.believed.map_or(0, |(id, _)| id);
        let (index, (_, sent, _)) = self.sent.iter().enumerate().find(|(_, (id, ..))| *id > after).filter(|_| self.silent)?;
        Some((index, *sent + SILENT))
    }

    /// When [`Self::tick`] has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.next_believed().map(|(_, due)| due)
    }

    /// Takes frames long underway as shown on a terminal that answers
    /// nothing. They stay underway: it may answer yet.
    pub fn tick(&mut self, now: Instant) {
        while let Some((index, _)) = self.next_believed().filter(|(_, due)| now >= *due) {
            let (id, _, sheets) = &self.sent[index];
            let (id, sheets) = (*id, sheets.clone());
            self.show(sheets);
            self.believed = Some((id, now));
        }
    }

    /// The screen went away.
    pub fn left(&mut self) {
        for sheet in self.shown.drain(..).chain(self.sent.drain(..).flat_map(|(_, _, sheets)| sheets)) {
            sheet.gate.left(self.viewer);
        }
        (self.answered, self.silent, self.believed) = (false, false, None);
    }

    /// The panel at `col`, `row` of the frame the screen shows, and its
    /// target there.
    pub fn hit(&self, col: u16, row: u16) -> Option<(u32, Option<u32>)> {
        let inside = |rect: &Rect, col: i32, row: i32| (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row);
        let sheet = self.shown.iter().rev().find(|sheet| inside(&sheet.rect, col.into(), row.into()))?;
        let (col, row) = (i32::from(col) - sheet.rect.left, i32::from(row) - sheet.rect.top);
        Some((sheet.panel, sheet.targets.iter().rev().find(|target| inside(&target.rect, col, row)).map(|target| target.action)))
    }
}

#[cfg(test)]
mod tests;
