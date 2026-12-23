// SPDX-License-Identifier: AGPL-3.0-only
//! The one place that decides whether an answer that allows something may go
//! out. Every way of answering ends here: Enter, a click or a touch in the
//! side chat and the prompt box, the Feed's Approve, the native window, a
//! phone. An [`Answer`] or an [`Approval`] can't be made anywhere else.
//!
//! An answer allows only what you were shown:
//! - it is for the very request on screen, by a [`Ticket`] over all of it, so
//!   one that took another's place or grew a second call is a new one;
//! - every row of it, its question and its answers too, was in a frame that
//!   arrived at the screen the answer comes from ([`crate::output`]), from
//!   the first on without a gap, at one width, with nothing over it;
//! - all of it has been there for [`DELAY`], so a key meant for something
//!   else doesn't land on it, and [`AFTER_KEY`] has passed since the last
//!   page, answer or held key;
//! - the key was pressed, not held.
//!
//! Whatever isn't known counts against it: a request no frame showed can't
//! be allowed. A refusal is always taken, for the request it was meant for.
//! Whoever only watches (a guest with a share code) answers nothing.

use std::collections::VecDeque;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher as _, Hash};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zydra_proto::input::KeyAction;
pub use zydra_ui::surface::Seen;

use crate::chat::{Approval as Job, Asked};

/// How long a request is on screen before an answer can allow it.
pub const DELAY: Duration = Duration::from_millis(500);
/// How long after a page was turned or an answer given. Longer than any
/// usual wait before a held key repeats (X's is 660 ms): a terminal that
/// sends repeats as presses shows it is held by then ([`HELD`]).
pub const AFTER_KEY: Duration = Duration::from_millis(750);
/// Presses closer than this are one held key.
const HELD: Duration = Duration::from_millis(120);

/// A request, or a job to approve, by all it says. Seeded anew in each
/// process: an agent can't make two that share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket(u64);

impl Ticket {
    /// The part a click target's action id carries.
    pub fn tag(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// What a watched widget reports its rows under.
    pub fn key(self) -> u64 {
        self.0
    }
}

/// How an answer came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Key(KeyAction),
    /// A click on a target drawn for the ticket with this tag (as many of
    /// its bits as `mask` has).
    Click { tag: u32, mask: u32 },
}

/// What the gate says to an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Go,
    /// Not all of it was on screen: show the next part.
    Unread,
    /// Not on this screen yet, or too short a time.
    Early,
    /// A held key, a click meant for another request, or a screen that may
    /// not answer.
    No,
}

/// Your answer to a permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    request: u64,
    revision: u32,
    option: String,
}

impl Answer {
    pub fn request(&self) -> u64 {
        self.request
    }

    /// Of the request's text it was given to.
    pub fn revision(&self) -> u32 {
        self.revision
    }

    pub fn option(&self) -> &str {
        &self.option
    }

    /// An answer given on a phone, whose page shows the whole request at
    /// once and names it by a hash of all of it: `whole` says it did show all
    /// of it, else only a refusal is an answer.
    pub fn from_phone(asked: &Asked, option: &str, whole: bool) -> Option<Self> {
        let choice = asked.options.iter().find(|choice| choice.id == option)?;
        (whole || !allows(&choice.kind)).then(|| Self { request: asked.request, revision: asked.revision, option: choice.id.clone() })
    }
}

/// Your approval of a job, as it was shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    job: String,
    hash: String,
}

impl Approval {
    pub fn job(&self) -> &str {
        &self.job
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }
}

/// Whether an option of this kind (ACP's) lets the call run: every kind but
/// a refusal.
pub fn allows(kind: &str) -> bool {
    !kind.starts_with("reject")
}

/// One screen's requests: what was shown of each, and when. Shared by clones
/// of the screen that owns it.
#[derive(Clone, Default)]
pub struct Gate(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    hasher: RandomState,
    views: Vec<View>,
    /// The screen in place: what is drawn and pressed now is its.
    viewer: u32,
    /// It only watches.
    watches: bool,
    /// The input being read came before what the screen is taken to show.
    waited: bool,
    /// The rows of the last drawing, sent or not: what a scroll starts from.
    composed: Vec<Seen>,
    /// The requests drawn lately, for a refusal that comes late.
    known: VecDeque<Known>,
    /// The last page turned, answer given or key held, and the last press of
    /// a key that answers.
    acted: Option<Instant>,
    pressed: Option<Instant>,
    /// Tests move the clock instead of waiting.
    ahead: Duration,
}

struct Known {
    ticket: Ticket,
    session: String,
    request: u64,
    /// Its answers that refuse: their place and id.
    refusals: Vec<(usize, String)>,
}

/// A request in one panel of one screen, at one width.
struct View {
    viewer: u32,
    panel: u32,
    ticket: u64,
    width: u16,
    rows: u32,
    /// Rows read from the first on.
    read: u32,
    /// It is in the last frame that arrived.
    here: bool,
    /// Since when, with all of it read.
    whole: Option<Instant>,
}

/// Views kept: a few viewers' widths of a few requests.
const VIEWS: usize = 64;
/// Requests kept in [`State::known`].
const KNOWN: usize = 16;

impl State {
    fn now(&self) -> Instant {
        Instant::now() + self.ahead
    }

    /// When a request read whole since `since` can be allowed.
    fn ready(&self, since: Instant) -> Instant {
        let shown = since + DELAY;
        self.acted.map_or(shown, |acted| shown.max(acted + AFTER_KEY))
    }

    /// The views of `ticket` on the screen in place.
    fn here(&self, ticket: Ticket) -> impl Iterator<Item = &View> {
        self.views.iter().filter(move |view| view.viewer == self.viewer && view.ticket == ticket.0 && view.here)
    }

    fn verdict(&self, ticket: Ticket) -> Verdict {
        if self.here(ticket).next().is_none() {
            return Verdict::Early;
        }
        let Some(since) = self.here(ticket).filter_map(|view| view.whole).min() else { return Verdict::Unread };
        if self.now() >= self.ready(since) { Verdict::Go } else { Verdict::Early }
    }
}

impl Gate {
    fn with<T>(&self, act: impl FnOnce(&mut State) -> T) -> T {
        act(&mut self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn ticket(&self, of: impl Hash) -> Ticket {
        self.with(|state| Ticket(state.hasher.hash_one(of)))
    }

    /// Request `asked` of session `session`: who asks, all of the call and
    /// the answers offered.
    pub fn request(&self, session: &str, asked: &Asked) -> Ticket {
        let ticket = self.ticket(("request", session, asked.request, asked.revision, &asked.tool, &asked.options, asked.risk));
        self.with(|state| {
            if !state.known.iter().any(|known| known.ticket == ticket) {
                state.known.truncate(KNOWN - 1);
                let refusals = asked.options.iter().enumerate().filter(|(_, choice)| !allows(&choice.kind)).map(|(index, choice)| (index, choice.id.clone())).collect();
                state.known.push_front(Known { ticket, session: session.to_owned(), request: asked.request, refusals });
            }
        });
        ticket
    }

    pub fn job(&self, job: &Job, schedule: &str) -> Ticket {
        self.ticket(("job", &job.job, &job.hash, &job.title, &job.text, &job.tools, &job.change, schedule))
    }

    /// Screen `viewer` is in place: the drawings and presses from here on are
    /// its, until another is. One that only `watches` can't answer. Input that
    /// `waited` since before what the screen is taken to show allows nothing.
    pub fn screen(&self, viewer: u32, watches: bool, waited: bool) {
        self.with(|state| (state.viewer, state.watches, state.waited) = (viewer, watches, waited));
    }

    /// The screen in place only watches.
    pub(crate) fn watched(&self) -> bool {
        self.with(|state| state.watches)
    }

    /// The screen in place was drawn with these rows, which may never go out.
    pub fn drew(&self, seen: &[Seen]) {
        self.with(|state| state.composed = seen.to_vec());
    }

    /// A frame arrived at screen `viewer` whose panel `panel` shows these
    /// rows. A request that isn't among them left it.
    pub fn frame(&self, viewer: u32, panel: u32, seen: &[Seen]) {
        self.with(|state| {
            let now = state.now();
            for view in state.views.iter_mut().filter(|view| (view.viewer, view.panel) == (viewer, panel)) {
                if !seen.iter().any(|seen| (seen.key, seen.width) == (view.ticket, view.width)) {
                    (view.here, view.whole) = (false, None);
                }
            }
            for seen in seen {
                let at = state.views.iter().position(|view| (view.viewer, view.panel, view.ticket, view.width) == (viewer, panel, seen.key, seen.width)).unwrap_or_else(|| {
                    if state.views.len() >= VIEWS {
                        state.views.remove(0);
                    }
                    state.views.push(View { viewer, panel, ticket: seen.key, width: seen.width, rows: seen.rows, read: 0, here: true, whole: None });
                    state.views.len() - 1
                });
                let view = &mut state.views[at];
                view.here = true;
                if view.rows != seen.rows {
                    (view.rows, view.read, view.whole) = (seen.rows, 0, None);
                }
                // A gap is not read over.
                if seen.from <= view.read {
                    view.read = view.read.max(seen.to);
                }
                if view.rows > 0 && view.read >= view.rows {
                    view.whole.get_or_insert(now);
                }
            }
        });
    }

    /// Screen `viewer` went away: what it was shown counts for no other.
    pub fn left(&self, viewer: u32) {
        self.with(|state| state.views.retain(|view| view.viewer != viewer));
    }

    /// Nothing of screen `viewer` shows.
    pub fn hidden(&self, viewer: u32) {
        self.with(|state| state.views.iter_mut().filter(|view| view.viewer == viewer).for_each(|view| (view.here, view.whole) = (false, None)));
    }

    /// Whether an answer `by` a key or a click may allow (or with
    /// `allow` false refuse) `ticket` now. A press counts from here on.
    pub fn verdict(&self, by: By, ticket: Ticket, allow: bool) -> Verdict {
        self.with(|state| {
            if state.watches {
                return Verdict::No;
            }
            match by {
                By::Click { tag, mask } if tag != ticket.tag() & mask => return Verdict::No,
                By::Click { .. } => {}
                By::Key(action) => {
                    let now = state.now();
                    let held = state.pressed.replace(now).is_some_and(|last| now.duration_since(last) < HELD);
                    if held || action != KeyAction::Press {
                        // It may be held on, with a gap in between.
                        state.acted = Some(now);
                        return Verdict::No;
                    }
                    // A key names no request: it is for the one it was
                    // pressed at.
                    if state.here(ticket).next().is_none() {
                        return Verdict::Early;
                    }
                }
            }
            match allow {
                true if state.waited => Verdict::Early,
                true => state.verdict(ticket),
                false => Verdict::Go,
            }
        })
    }

    /// Whether `ticket` can be allowed now: its button says so.
    pub fn open(&self, ticket: Ticket) -> bool {
        self.with(|state| !state.watches && state.verdict(ticket) == Verdict::Go)
    }

    /// Your answer to `asked` with its option `option`, if it may go out.
    pub fn answer(&self, by: By, session: &str, asked: &Asked, option: usize) -> Result<Answer, Verdict> {
        let choice = asked.options.get(option).ok_or(Verdict::No)?;
        match self.verdict(by, self.request(session, asked), allows(&choice.kind)) {
            Verdict::Go => {
                self.acted();
                Ok(Answer { request: asked.request, revision: asked.revision, option: choice.id.clone() })
            }
            other => Err(other),
        }
    }

    /// The refusal a click meant for a request that is no longer the one on
    /// top, or says more by now: `option` of the one drawn with `tag`, where
    /// it is still among `open` of `session`.
    pub fn late_refusal(&self, tag: u32, mask: u32, option: usize, session: &str, open: &[Asked]) -> Option<Answer> {
        self.with(|state| {
            let known = state.known.iter().find(|known| known.ticket.tag() & mask == tag && known.session == session).filter(|_| !state.watches)?;
            let (_, id) = known.refusals.iter().find(|(index, _)| *index == option)?;
            let asked = open.iter().find(|asked| asked.request == known.request)?;
            let choice = asked.options.iter().find(|choice| choice.id == *id && !allows(&choice.kind))?;
            Some(Answer { request: asked.request, revision: asked.revision, option: choice.id.clone() })
        })
    }

    /// Your approval of `job`, if it may go out.
    pub fn approve(&self, by: By, job: &Job, schedule: &str) -> Result<Approval, Verdict> {
        match self.verdict(by, self.job(job, schedule), true) {
            Verdict::Go => {
                self.acted();
                Ok(Approval { job: job.job.clone(), hash: job.hash.clone() })
            }
            other => Err(other),
        }
    }

    /// A page was turned or an answer given.
    pub fn acted(&self) {
        self.with(|state| state.acted = Some(state.now()));
    }

    /// The first row of `ticket` not read yet on the screen in place.
    pub fn read(&self, ticket: Ticket) -> u32 {
        self.with(|state| state.here(ticket).map(|view| view.read).max().unwrap_or(0))
    }

    /// The rows of `ticket` that scroll, from and up to, in the last drawing.
    pub fn drawn(&self, ticket: Ticket) -> Option<(u32, u32)> {
        self.with(|state| {
            let rows = || state.composed.iter().filter(|seen| seen.key == ticket.0 && seen.scrolls);
            Some((rows().map(|seen| seen.from).min()?, rows().map(|seen| seen.to).max()?))
        })
    }

    /// When a request on screen, all of it read, can next be allowed: its
    /// button changes then.
    pub fn next_change(&self) -> Option<Instant> {
        self.with(|state| {
            let now = state.now();
            state.views.iter().filter_map(|view| Some(state.ready(view.whole?))).filter(|at| *at > now).min().map(|at| at - state.ahead)
        })
    }

    /// For tests: `time` passes.
    #[doc(hidden)]
    pub fn pass(&self, time: Duration) {
        self.with(|state| state.ahead += time);
    }
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate")
    }
}

impl Gate {
    /// The same gate, not only as open.
    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl PartialEq for Gate {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Gate {}

#[cfg(test)]
mod tests;
