// SPDX-License-Identifier: AGPL-3.0-only
//! The client's own state between frames, and the input that changes it
//! without a round trip: hover, scrollback through the history the mirror
//! holds (and the `HistoryRequest` pages it lacks, one outstanding per
//! pane), a Cosmoja drag drawn where the shared rules put it, clicks on the
//! chrome the client draws, and notification toasts. Hover is drawn here
//! at once and also goes to the guest as pointer moves (one per cell, a
//! pixel window's pixels at most every 16 ms), as Kitty's motion reports
//! do over SSH: menus follow it, pages and apps see the pointer, the
//! timeline shows its tips, the pointer takes the guest's shape. The
//! pointer on Cosmoja's dock or the timeline's sheet over it also raises
//! the sheet (`CosmojaInput::Timeline`).
//!
//! [`Ui::event`] takes one input event with the frame it landed on and
//! returns what to send, each with the pane revision to stamp it with; the
//! caller stamps the scene revision the frame drew.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use zydra_proto::client::Events;
use zydra_proto::cosmoja::drag::{dragged, move_step, restored_at};
use zydra_proto::cosmoja::snap::{Armed, Reach, align};
use zydra_proto::cosmoja::{
    CosmojaInput, Drag, DragPhase, FrameHit, Geometry, LayoutMode, Point, SnapZone, WindowAction, WindowState, clamp, dock_shelf_rect, min_size,
    point_at,
};
use zydra_proto::input::{Button, HistoryRequest, InputEvent, Key, KeyAction, Pointer, PointerAction, PointerPos, Scroll, mods};
use zydra_proto::mirror::Mirror;
use zydra_proto::control::Welcome;
use zydra_proto::scene::PanelKind;
use zydra_proto::{Capability, Rect, Screen};

use super::cosmoja::snap_frame;
use super::panes;
use super::predict::{PaneView, PredictedCell, Predictor};
use crate::frame::{Frame, Hit, PaneKey, SourceId};
use crate::term::input::{Event, Mouse, Wheel};

/// Something to send: the pane revision to stamp it with, and the event.
pub type Send = (u64, InputEvent);

/// Rows a wheel notch scrolls through the history, as a notch scrolls a
/// terminal (`frontend/src/app/input/wheel.ts`).
const WHEEL_ROWS: i64 = 3;
/// History rows asked for at once, at most the Welcome's `history_page`.
const PAGE_ROWS: u64 = 200;
/// An unanswered history request is given up after this long.
const PAGE_TIMEOUT: Duration = Duration::from_secs(5);
/// History rows each pane fetches ahead, newest first, while nothing
/// scrolls: all the guest keeps (10,000), within the mirror's cache. The
/// wheel and Shift+PageUp then scroll with no round trip.
const PREFETCH_ROWS: u64 = 10_000;
/// Rows per prefetch request: small, so a page never holds a pane's
/// live updates back for long behind it on the pane channel.
const PREFETCH_PAGE: u64 = 250;
/// How often panes are checked for history still to fetch, and how long
/// after the Welcome the first check waits.
const PREFETCH_EVERY: Duration = Duration::from_millis(100);
const PREFETCH_AFTER_WELCOME: Duration = Duration::from_millis(800);
/// A pane whose last page could not apply waits this long for the next.
const PREFETCH_RETRY: Duration = Duration::from_millis(500);
/// A drag's `MOVING` goes at most this often.
const DRAG_EVERY: Duration = Duration::from_millis(50);
/// Two clicks on a title bar this close are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// How long a toast stays up.
const TOAST: Duration = Duration::from_secs(8);
/// Toasts shown at once.
const MAX_TOASTS: usize = 3;
/// The timeline's sheet stays up this long after the pointer leaves the
/// dock and the sheet (`CosmojaInput::Timeline`).
const TIMELINE_LINGER: Duration = Duration::from_millis(300);
/// Hover inside one cell (a pixel window's pixels) goes at most this often;
/// a move to another cell goes at once.
const HOVER_EVERY: Duration = Duration::from_millis(16);

/// One source's connection's input state ([`Ui::source`]). Its maps go by
/// that source's pane handles; a press, a wheel notch or a hover on
/// another source's window sends this source nothing (spec 8.4).
#[derive(Debug, Default)]
pub struct Ui {
    /// The source whose connection this is: the windows and panes it
    /// answers for, by their handles there.
    source: SourceId,
    /// The pointer's cell, for hover.
    pointer: Option<(u16, u16)>,
    /// This source's panes scrolled through their history, by handle.
    scroll: HashMap<u32, PaneScroll>,
    drag: Option<DragState>,
    pressed: Pressed,
    /// The Welcome granted `COSMOJA_INPUT`: clicks on the chrome go as
    /// `InputEvent::Cosmoja`.
    cosmoja_input: bool,
    /// The Welcome granted `ASK_BUTTON`: Cosmoja's title bars carry the
    /// Ask button, whose click sends `WindowAction::ASK`.
    ask_button: bool,
    /// The most rows one history request may ask for (`Limits`).
    history_page: u16,
    /// The last click on a title bar, for a double click.
    title_click: Option<(u32, Instant)>,
    /// The notification ids the scene held when last seen; `None` before
    /// this connection's first scene, whose notifications are history.
    known: Option<HashSet<u64>>,
    /// Toasts up, oldest first, with when each goes.
    toasts: Vec<(u64, Instant)>,
    /// The pointer holds the timeline's sheet up.
    timeline: TimelineHover,
    /// The hover sent last, and one held back by [`HOVER_EVERY`].
    hover: HoverSend,
    /// The panel under the pointer, its selection when the pointer came
    /// onto the cell, and the cell.
    hover_panel: Option<(u32, Option<u32>, (u16, u16))>,
    /// The Welcome granted `PREDICT`: the focused pane predicts its echo
    /// ([`super::predict`]).
    predicting: bool,
    /// `Key` and `Text` inputs sent on this connection, as the desktop
    /// counts them for its `InputAck`.
    key_inputs: u64,
    /// The pane the predictor's state belongs to.
    predicted_pane: Option<u32>,
    predictor: Predictor,
    /// Windows easing to their new places under Tiling.
    slides: super::slide::Slides,
    /// When the next step of a pane's easing scroll is due.
    scrolling: Option<Instant>,
    /// The Tiling gap a left press took: the desktop resizes its columns
    /// while the button is held, and the guide stays lit.
    gap: Option<super::gaps::Gap>,
    /// The desktop's clock less UTC in seconds, once its timeline sheet
    /// has written a time ([`super::past::desktop_zone`]); a new
    /// connection is to the same desktop and keeps it.
    zone: Option<i64>,
    /// When the next sweep for history to prefetch is due, and when the
    /// first may run (a moment after the Welcome, so the first screens go
    /// out before any history).
    prefetch_at: Option<Instant>,
}

/// Whether the client asked for the timeline's sheet over the dock, and
/// since when the pointer has been off the dock and the sheet.
#[derive(Debug, Default)]
struct TimelineHover {
    open: bool,
    left: Option<Instant>,
}

/// The hover sent last (where and when), and the newest one held back.
#[derive(Debug, Default)]
struct HoverSend {
    sent: Option<(PointerPos, Instant)>,
    held: Option<Send>,
}

#[derive(Debug, Default)]
struct PaneScroll {
    /// The first row shown while scrolled back; `None` at the live screen.
    anchor: Option<u64>,
    /// The open history request: when it went and the last row it asked
    /// for.
    page: Option<(Instant, u64)>,
    /// Where the next request starts after a page the server cut short.
    resume: Option<u64>,
    /// The first row drawn while it eases to `anchor`, as the SSH desktop
    /// eases a scroll: a notch's rows go over a few frames.
    slide: Option<zydra_layout::camera::Tween>,
    /// No prefetch before this: the last page came for an older revision
    /// (the pane changed meanwhile), so a busy pane is not asked every
    /// sweep for pages that cannot apply.
    prefetch_after: Option<Instant>,
}

/// What a left press went to, so its moves and release go there too.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Pressed {
    /// Nothing: moves and the release go to the desktop as pointer input.
    #[default]
    Desktop,
    /// Something the client answered (a panel target, a button, the
    /// dock): its moves and release send nothing.
    Taken,
    /// A Cosmoja title bar or resize band: a drag.
    Drag,
}

#[derive(Clone, Debug)]
struct DragState {
    window: u32,
    edges: u8,
    start: Geometry,
    origin: Point,
    /// The cell pressed: a release there without a move is a click.
    cell: (u16, u16),
    armed: Armed,
    reach: Reach,
    min: (u16, u16),
    work: Rect,
    others: Vec<Geometry>,
    shown: Geometry,
    pointer: Point,
    snap: Option<(SnapZone, Geometry)>,
    moved: bool,
    sent: Option<Instant>,
    /// A `MOVING` waits for [`DRAG_EVERY`] to pass.
    pending: bool,
}

/// Where a dragged window shows before the guest answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DragPreview {
    pub window: u32,
    pub geometry: Geometry,
    /// The frame a drop now would snap to, in cells.
    pub snap: Option<Rect>,
}

impl Ui {
    pub fn new(source: SourceId) -> Self {
        Self { source, ..Self::default() }
    }

    /// The source it answers for.
    pub fn source(&self) -> SourceId {
        self.source
    }

    /// `pane` of this source.
    fn pane_key(&self, pane: u32) -> PaneKey {
        PaneKey { source: self.source, pane }
    }

    /// A new connection's Welcome: what was held of the last one goes.
    /// The keys and texts this connection sent so far, as the desktop counts
    /// them (`InputAck`).
    pub fn inputs(&self) -> u64 {
        self.key_inputs
    }

    /// The scene shown moved without a batch (a navigation guess went over
    /// it, or went): every window eases from where it was drawn.
    pub fn moved(&mut self, mirror: &Mirror, now: Instant) {
        let Some(scene) = mirror.scene() else { return };
        let change = zydra_proto::client::SceneChange {
            revision: scene.revision,
            snapshot: false,
            parts: zydra_proto::client::SceneParts::default(),
            windows: scene.windows.iter().map(|window| window.handle).collect(),
            panels: Vec::new(),
            motion: zydra_proto::scene::Motion::Animate,
            bounce: None,
        };
        self.slides.change(&change, mirror, now);
    }

    pub fn welcome(&mut self, welcome: &Welcome) {
        let predicting = welcome.capabilities.contains(&Capability::PREDICT);
        *self = Self {
            source: self.source,
            pointer: self.pointer,
            zone: self.zone,
            cosmoja_input: welcome.capabilities.contains(&Capability::COSMOJA_INPUT),
            ask_button: welcome.capabilities.contains(&Capability::ASK_BUTTON) && welcome.capabilities.contains(&Capability::COSMOJA_INPUT),
            history_page: welcome.limits.history_page,
            predicting,
            predictor: Predictor::new(predicting),
            prefetch_at: Some(Instant::now() + PREFETCH_AFTER_WELCOME),
            ..Self::default()
        };
    }

    /// Cosmoja's title bars carry the Ask button.
    pub fn ask_button(&self) -> bool {
        self.ask_button
    }

    pub fn pointer(&self) -> Option<(u16, u16)> {
        self.pointer
    }

    /// The desktop's clock less UTC, once known.
    pub fn desktop_zone(&self) -> Option<i64> {
        self.zone
    }

    /// The windows easing to their new places.
    pub fn slides(&self) -> &super::slide::Slides {
        &self.slides
    }

    /// A window is being dragged and has moved.
    /// The Tiling gap a held left button is dragging.
    pub fn gap_drag(&self) -> Option<super::gaps::Gap> {
        self.gap
    }

    pub fn dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.moved)
    }

    pub fn drag_preview(&self) -> Option<DragPreview> {
        let drag = self.drag.as_ref().filter(|drag| drag.moved)?;
        Some(DragPreview { window: drag.window, geometry: drag.shown, snap: drag.snap.map(|(zone, geometry)| snap_frame(zone, geometry, drag.work)) })
    }

    /// The first row pane `pane` shows; another source's pane is at its
    /// live screen, as far as this source's scrolling goes.
    pub fn first_row(&self, pane: PaneKey, state: &zydra_proto::mirror::PaneMirror) -> u64 {
        let Some(scroll) = self.scroll.get(&pane.pane).filter(|_| pane.source == self.source) else { return state.top() };
        match scroll.slide {
            Some(slide) => (slide.position.round().max(0.0) as u64).max(state.first_existing()).min(state.top()),
            None => panes::first_row(scroll.anchor, state),
        }
    }

    /// The predicted echo to draw over pane `pane`: its cells and, once
    /// they moved it, the cursor (stable row index and column). None for
    /// another source's pane.
    pub fn predicted(&self, pane: PaneKey) -> Option<(Vec<PredictedCell>, Option<(u64, u16)>)> {
        if !self.predicting || pane.source != self.source || self.predicted_pane != Some(pane.pane) {
            return None;
        }
        Some((self.predictor.shown(), self.predictor.shown_cursor()))
    }

    /// The predictor's view of pane `pane`.
    fn pane_view<'a>(&self, mirror: &'a Mirror, pane: u32) -> Option<PaneView<'a>> {
        let state = mirror.pane(pane)?;
        Some(PaneView { state, live: self.scroll.get(&pane).is_none_or(|scroll| scroll.anchor.is_none()) })
    }

    /// Settles the predictions against the focused pane as the mirror
    /// holds it now.
    pub fn settle(&mut self, mirror: &Mirror, now: Instant) {
        if !self.predicting {
            return;
        }
        let screen = self.predicted_pane.and_then(|pane| self.pane_view(mirror, pane));
        self.predictor.reconcile(screen, now);
    }

    /// The notifications whose toasts are up, oldest first.
    pub fn toasts(&self) -> impl DoubleEndedIterator<Item = u64> + '_ {
        let skip = self.toasts.len().saturating_sub(MAX_TOASTS);
        self.toasts[skip..].iter().map(|(id, _)| *id)
    }

    /// When [`Ui::tick`] has something to do next.
    pub fn deadline(&self) -> Option<Instant> {
        let toast = self.toasts.iter().map(|(_, until)| *until).min();
        let drag = self.drag.as_ref().filter(|drag| drag.pending).map(|drag| drag.sent.map_or_else(Instant::now, |sent| sent + DRAG_EVERY));
        let sheet = self.timeline.left.map(|left| left + TIMELINE_LINGER);
        // A prediction the desktop leaves unanswered expires.
        let predicted = self.predictor.expires_at().filter(|_| self.predicting).map(|at| at + Duration::from_millis(1));
        let hover = self.hover.held.as_ref().and(self.hover.sent).map(|(_, at)| at + HOVER_EVERY);
        toast.into_iter().chain(drag).chain(sheet).chain(predicted).chain(hover).chain(self.slides.deadline()).chain(self.scrolling).min()
    }

    /// Time passed: toasts expire, a held `MOVING` goes, the timeline's
    /// sheet closes once the pointer has been away long enough.
    pub fn tick(&mut self, now: Instant) -> Vec<Send> {
        self.toasts.retain(|(_, until)| *until > now);
        self.slides.tick(now);
        for scroll in self.scroll.values_mut() {
            if let Some(slide) = &mut scroll.slide {
                slide.tick(now);
                if !slide.is_moving() {
                    scroll.slide = None;
                }
            }
        }
        self.scrolling = self.scroll.values().any(|scroll| scroll.slide.is_some()).then(|| now + zydra_layout::camera::FRAME_INTERVAL);
        let mut sends = match &mut self.drag {
            Some(drag) if drag.pending && drag.sent.is_none_or(|sent| now >= sent + DRAG_EVERY) => vec![moving(drag, now)],
            _ => Vec::new(),
        };
        if self.timeline.left.is_some_and(|left| now >= left + TIMELINE_LINGER) {
            self.timeline = TimelineHover::default();
            sends.push((0, InputEvent::Cosmoja(CosmojaInput::Timeline { open: false })));
        }
        if self.hover.sent.is_some_and(|(_, at)| now >= at + HOVER_EVERY)
            && let Some(held) = self.hover.held.take()
        {
            sends.extend(self.hover_to(held, now));
        }
        sends
    }

    /// One batch from the server: answered history pages, arrived
    /// notifications, and what the scene no longer holds.
    pub fn batch(&mut self, events: &Events, mirror: &Mirror, now: Instant) {
        if let Some(inputs) = events.ack {
            self.predictor.ack(inputs);
        }
        for loaded in &events.history {
            let Some(scroll) = self.scroll.get_mut(&loaded.pane) else { continue };
            let page = scroll.page.take();
            if loaded.applied {
                // A page may be shorter than asked (the server caps its
                // bytes): ask for the rest next, not for the same rows.
                let next = loaded.start + u64::from(loaded.count);
                scroll.resume = page.filter(|(_, last)| loaded.count > 0 && next <= *last).map(|_| next);
            } else {
                scroll.prefetch_after = Some(now + PREFETCH_RETRY);
            }
        }
        if let Some(change) = &events.scene {
            self.slides.change(change, mirror, now);
            self.notifications(mirror, now);
            self.scroll.retain(|pane, _| mirror.pane(*pane).is_some());
            let held = |window: u32| mirror.cosmoja().is_some_and(|cosmoja| cosmoja.windows.iter().any(|placed| placed.handle == window));
            if self.drag.as_ref().is_some_and(|drag| !held(drag.window)) {
                self.drag = None;
                self.pressed = Pressed::Taken;
            }
            if let Some(zydra_proto::scene::Mode::Past(past)) = mirror.rich().map(|rich| rich.mode)
                && let Some(scene) = mirror.scene()
            {
                let lines = super::past::sheet_lines(scene);
                self.zone = super::past::desktop_zone(lines.iter().map(String::as_str), past.time, self.zone).or(self.zone);
            }
        }
        self.settle(mirror, now);
    }

    /// The notifications the first scene held (`Update::Batch`'s history).
    /// The mirror may be past that scene already: what came right behind it
    /// is news.
    pub fn first_scene(&mut self, ids: Vec<u64>) {
        self.known = Some(ids.into_iter().collect());
    }

    fn notifications(&mut self, mirror: &Mirror, now: Instant) {
        let Some(scene) = mirror.scene() else { return };
        let current: HashSet<u64> = scene.notifications.iter().map(|notification| notification.id).collect();
        self.toasts.retain(|(id, _)| current.contains(id));
        if let Some(known) = &self.known {
            for notification in scene.notifications.iter().filter(|notification| !known.contains(&notification.id)) {
                self.toasts.push((notification.id, now + TOAST));
            }
        }
        self.known = Some(current);
    }

    /// One input event on the frame `drawn`: what to send for it.
    pub fn event(&mut self, event: Event, drawn: &Frame, mirror: &Mirror, now: Instant) -> Vec<Send> {
        let focused = super::focus(mirror).and_then(|(_, pane)| pane);
        let focused_revision = focused.map_or(0, |pane| drawn.drawn.pane(self.pane_key(pane)));
        let sends = match event {
            Event::Key(key) => self.key(key, focused, focused_revision, mirror, now),
            Event::Text { text, paste } => {
                if let Some(pane) = focused {
                    self.jump(pane);
                }
                vec![(focused_revision, InputEvent::Text { text, paste })]
            }
            Event::Mouse(mouse) => self.mouse(mouse, drawn, mirror, now),
            Event::Wheel(wheel) => self.wheel(wheel, drawn, mirror, now),
            Event::Focus(_) => Vec::new(),
        };
        for (_, event) in &sends {
            if !matches!(event, InputEvent::Key(_) | InputEvent::Text { .. }) {
                continue;
            }
            // The desktop counts every key and text it takes, releases too.
            self.key_inputs += 1;
            if !self.predicting {
                continue;
            }
            if self.predicted_pane != focused {
                self.predictor.reset_pane();
                self.predicted_pane = focused;
            }
            match event {
                InputEvent::Key(key) => {
                    let screen = focused.and_then(|pane| self.pane_view(mirror, pane));
                    self.predictor.key(key, self.key_inputs, screen, now);
                }
                _ => self.predictor.unpredicted(self.key_inputs),
            }
        }
        sends
    }

    fn key(&mut self, key: Key, focused: Option<u32>, revision: u64, mirror: &Mirror, now: Instant) -> Vec<Send> {
        // Shift+PageUp/PageDown page through the focused shell's history
        // here, as a terminal's own scrollback does: no round trip. A
        // program that reads the mouse, or a full-screen one, gets the key.
        let page = match key.key.as_str() {
            "PageUp" => -1,
            "PageDown" => 1,
            _ => 0,
        };
        if page != 0
            && key.mods == mods::SHIFT
            && let Some(pane) = focused
            && let Some(state) = mirror.pane(pane)
            && !state.modes().mouse
            && !state.modes().alt_screen
        {
            if key.action != KeyAction::Release {
                let rows = i64::from(state.size().rows.max(2)) - 1;
                self.scroll_by(pane, state, page * rows, now);
            }
            return Vec::new();
        }
        if key.action != KeyAction::Release {
            if key.key == "Escape"
                && let Some(drag) = self.drag.take()
            {
                self.pressed = Pressed::Taken;
                let cancel = Drag { window: drag.window, edges: drag.edges, geometry: drag.start, pointer: drag.pointer, phase: DragPhase::CANCEL };
                return vec![(0, InputEvent::Cosmoja(CosmojaInput::Drag(cancel)))];
            }
            let modifier = matches!(key.key.as_str(), "Shift" | "Control" | "Alt" | "Meta" | "AltGraph" | "CapsLock" | "Fn" | "OS" | "Hyper" | "Super");
            if !modifier && let Some(pane) = focused {
                self.jump(pane);
            }
        }
        vec![(revision, InputEvent::Key(key))]
    }

    /// Back to the live screen.
    fn jump(&mut self, pane: u32) {
        if let Some(scroll) = self.scroll.get_mut(&pane) {
            scroll.anchor = None;
            scroll.slide = None;
        }
    }

    fn mouse(&mut self, mouse: Mouse, drawn: &Frame, mirror: &Mirror, now: Instant) -> Vec<Send> {
        let (col, row) = (mouse.pos.col, mouse.pos.row);
        self.pointer = Some((col, row));
        let at = drawn.hits.at(col, row);
        let hit = at.map(|at| at.hit);
        // Another source's window under the pointer: a press there is no
        // input of this source's (its moves and release go nowhere too),
        // nor is a hover.
        if hit.and_then(Hit::source).is_some_and(|source| source != self.source) {
            match mouse.action {
                PointerAction::Press => {
                    self.pressed = Pressed::Taken;
                    return Vec::new();
                }
                PointerAction::Move if mouse.button == Button::None && self.pressed != Pressed::Drag => return Vec::new(),
                _ => {}
            }
        }
        let mut sends = self.timeline_hover(on_timeline(drawn.screen, mirror, (col, row), hit), now);
        // A list's selection as the hover onto it found it: once the desktop
        // moves it (it follows the hover), its highlight is the one shown.
        if mouse.action == PointerAction::Move
            && mouse.button == Button::None
            && self.hover_panel.is_none_or(|(_, _, cell)| cell != (col, row))
        {
            self.hover_panel = match hit {
                Some(Hit::Panel { panel, action: Some(_) }) => {
                    mirror.scene().and_then(|scene| scene.panels.iter().find(|shown| shown.id == panel)).map(|shown| (panel, shown.selected, (col, row)))
                }
                _ => None,
            };
        }
        sends.extend(self.pointer_input(mouse, hit, drawn, mirror, now));
        sends
    }

    /// Whether the desktop moved panel `panel`'s selection since the
    /// pointer came onto the cell it is on: the desktop answered the hover.
    pub fn hover_answered(&self, panel: u32, selected: Option<u32>) -> bool {
        self.hover_panel.is_some_and(|(hovered, before, _)| hovered == panel && before != selected)
    }

    /// The pointer is on the dock or the timeline's sheet (`on`), or not:
    /// the sheet opens at once and closes [`TIMELINE_LINGER`] after the
    /// pointer left both ([`Ui::tick`]).
    fn timeline_hover(&mut self, on: bool, now: Instant) -> Vec<Send> {
        if !self.cosmoja_input {
            return Vec::new();
        }
        if on {
            self.timeline.left = None;
            if !self.timeline.open {
                self.timeline.open = true;
                return vec![(0, InputEvent::Cosmoja(CosmojaInput::Timeline { open: true }))];
            }
        } else if self.timeline.open && self.timeline.left.is_none() {
            self.timeline.left = Some(now);
        }
        Vec::new()
    }

    /// A hover move: sent at once when the pointer reached another cell,
    /// else (a pixel window's pixels) at most every [`HOVER_EVERY`], the
    /// newest held back for [`Ui::tick`]. The same place twice sends once.
    fn hover_to(&mut self, send: Send, now: Instant) -> Vec<Send> {
        let InputEvent::Pointer(pointer) = &send.1 else { return vec![send] };
        let pos = pointer.pos;
        match self.hover.sent {
            Some((sent, _)) if sent == pos => {
                self.hover.held = None;
                Vec::new()
            }
            Some((sent, at)) if (sent.col, sent.row) == (pos.col, pos.row) && now < at + HOVER_EVERY => {
                self.hover.held = Some(send);
                Vec::new()
            }
            _ => {
                self.hover = HoverSend { sent: Some((pos, now)), held: None };
                vec![send]
            }
        }
    }

    fn pointer_input(&mut self, mouse: Mouse, hit: Option<Hit>, drawn: &Frame, mirror: &Mirror, now: Instant) -> Vec<Send> {
        let (col, row) = (mouse.pos.col, mouse.pos.row);
        let pane_revision = match hit {
            Some(Hit::Pane { pane, .. }) => drawn.drawn.pane(self.pane_key(pane)),
            _ => 0,
        };
        let px = surface_pixel(mouse.pos, drawn, self.source, mirror);
        let pointer = |action: PointerAction| {
            let pos = PointerPos { col, row, px };
            (pane_revision, InputEvent::Pointer(Pointer { pos, button: mouse.button, action, mods: mouse.mods }))
        };
        match (mouse.action, mouse.button) {
            // A title bar drag with no button held any more: its release
            // went unreported (let go outside the terminal's window), so it
            // drops where it last was.
            (PointerAction::Move, Button::None) if self.pressed == Pressed::Drag => {
                self.pressed = Pressed::Desktop;
                let mut sends = self.drop(now);
                sends.extend(self.hover_to(pointer(PointerAction::Move), now));
                sends
            }
            // Hover goes to the desktop as over SSH (menus follow it, a
            // page or an app sees the pointer, the pointer's shape); the
            // client also lights what it draws at once (`render::hover`).
            (PointerAction::Move, Button::None) => self.hover_to(pointer(PointerAction::Move), now),
            (PointerAction::Move, _) => match self.pressed {
                Pressed::Drag => self.drag_to(col, row, now).into_iter().collect(),
                Pressed::Taken => Vec::new(),
                Pressed::Desktop => vec![pointer(PointerAction::Move)],
            },
            (PointerAction::Release, _) => match std::mem::take(&mut self.pressed) {
                _ if self.gap.take().is_some() => vec![pointer(PointerAction::Release)],
                Pressed::Taken => Vec::new(),
                Pressed::Drag => self.drop(now),
                Pressed::Desktop => vec![pointer(PointerAction::Release)],
            },
            (PointerAction::Press, button) => {
                self.pressed = Pressed::Taken;
                if let Some(sends) = self.press(button, hit, (col, row), mirror, now) {
                    return sends;
                }
                self.pressed = Pressed::Desktop;
                if button == Button::Left && hit.is_none() && mouse.mods & (mods::ALT | mods::CTRL | mods::SUPER) == 0 {
                    self.gap = super::gaps::gap_under(mirror, (col, row));
                }
                let mut sends = Vec::new();
                if let Some(Hit::Window { window, .. } | Hit::Pane { window, .. }) = hit {
                    // A click on a pane's pictures focuses the pane.
                    let window = mirror.scene().map_or(window, |scene| super::owner_of(scene, window));
                    if mirror.scene().is_some_and(|scene| scene.focus != Some(window)) {
                        sends.push((0, InputEvent::Focus { window }));
                    }
                    if let Some(Hit::Pane { pane, .. }) = hit
                        && button == Button::Left
                    {
                        self.jump(pane);
                    }
                }
                sends.push(pointer(PointerAction::Press));
                sends
            }
        }
    }

    /// A press the client answers itself; `None` when it goes to the
    /// desktop as pointer input.
    fn press(&mut self, button: Button, hit: Option<Hit>, cell: (u16, u16), mirror: &Mirror, now: Instant) -> Option<Vec<Send>> {
        let cosmoja = |input: CosmojaInput| vec![(0, InputEvent::Cosmoja(input))];
        let window = |window: u32, action: WindowAction| cosmoja(CosmojaInput::Window { window, action });
        Some(match (button, hit?) {
            (Button::Left, Hit::Panel { panel, action: Some(action) }) => vec![(0, InputEvent::PanelAction { panel, action })],
            (_, Hit::Panel { action: None, .. }) => return None,
            (Button::Left, Hit::Live { pane, .. }) => {
                self.jump(pane);
                Vec::new()
            }
            (Button::Left, Hit::BackToLive) => {
                // Escape, the desktop's own way back to live.
                let escape = |action| (0, InputEvent::Key(Key { key: "Escape".to_owned(), code: "Escape".to_owned(), mods: 0, text: String::new(), action }));
                vec![escape(KeyAction::Press), escape(KeyAction::Release)]
            }
            (Button::Left, Hit::Overview { window, .. }) => vec![(0, InputEvent::Focus { window })],
            (Button::Left, Hit::Toast { id }) => {
                self.toasts.retain(|(toast, _)| *toast != id);
                let window = mirror.scene().and_then(|scene| scene.notifications.iter().find(|notification| notification.id == id)?.window);
                window.map(|window| (0, InputEvent::Focus { window })).into_iter().collect()
            }
            (_, Hit::Chrome { .. } | Hit::Dock { .. } | Hit::TopBar { .. }) if !self.cosmoja_input => return None,
            (Button::Left, Hit::Chrome { window: handle, part, .. }) => match part {
                FrameHit::Close => window(handle, WindowAction::CLOSE),
                FrameHit::Ask => window(handle, WindowAction::ASK),
                FrameHit::Minimise => window(handle, WindowAction::MINIMISE),
                FrameHit::Maximise => window(handle, WindowAction::TOGGLE_MAXIMISE),
                FrameHit::Title => {
                    if self.title_click.is_some_and(|(clicked, at)| clicked == handle && now.duration_since(at) < DOUBLE_CLICK) {
                        self.title_click = None;
                        window(handle, WindowAction::TOGGLE_MAXIMISE)
                    } else {
                        self.start_drag(handle, 0, cell, mirror);
                        Vec::new()
                    }
                }
                FrameHit::Resize(edges) => {
                    self.start_drag(handle, edges, cell, mirror);
                    Vec::new()
                }
                FrameHit::Content => return None,
            },
            (Button::Right, Hit::Chrome { window: handle, part: FrameHit::Title, .. }) => window(handle, WindowAction::MENU),
            (Button::Left, Hit::Dock { item }) => cosmoja(CosmojaInput::Dock { item }),
            (Button::Left, Hit::TopBar { action }) if action != 0 => cosmoja(CosmojaInput::TopBar { action }),
            (_, Hit::TopBar { .. }) => Vec::new(),
            _ => return None,
        })
    }

    fn start_drag(&mut self, window: u32, edges: u8, cell: (u16, u16), mirror: &Mirror) {
        let Some(cosmoja) = mirror.cosmoja().filter(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA) else { return };
        let Some(placed) = cosmoja.windows.iter().find(|placed| placed.handle == window) else { return };
        let work = cosmoja.layout.work_area;
        let origin = point_at(work, i32::from(cell.0), i32::from(cell.1));
        let reach = Reach::for_cells(work.width, work.height);
        let start = if placed.state == WindowState::MAXIMISED && edges == 0 { restored_at(placed.geometry, origin) } else { placed.geometry };
        let others = cosmoja
            .windows
            .iter()
            .filter(|other| other.handle != window && other.state == WindowState::NORMAL)
            .map(|other| other.geometry)
            .collect();
        self.drag = Some(DragState {
            window,
            edges,
            start,
            origin,
            cell,
            armed: Armed::at_start(origin, reach),
            reach,
            min: min_size(work.width, work.height),
            work,
            others,
            shown: start,
            pointer: origin,
            snap: None,
            moved: false,
            sent: None,
            pending: false,
        });
        self.pressed = Pressed::Drag;
    }

    /// The pointer moved during a drag: the window follows by the shared
    /// rules, and the guest hears at most every [`DRAG_EVERY`].
    fn drag_to(&mut self, col: u16, row: u16, now: Instant) -> Option<Send> {
        let drag = self.drag.as_mut()?;
        if !drag.moved && (col, row) == drag.cell {
            return None;
        }
        drag.moved = true;
        let pointer = point_at(drag.work, i32::from(col), i32::from(row));
        drag.pointer = pointer;
        drag.armed.step(pointer, drag.reach);
        let geometry = dragged(drag.start, drag.edges, drag.origin, pointer);
        if drag.edges == 0 {
            let (shown, snap) = move_step(geometry, drag.start, pointer, drag.armed, drag.reach, drag.min, &drag.others, drag.work);
            drag.shown = shown;
            drag.snap = snap;
        } else {
            let (aligned, _) = align(geometry, drag.edges, &drag.others, drag.reach);
            drag.shown = clamp(aligned, drag.min.0, drag.min.1);
            drag.snap = None;
        }
        drag.pending = true;
        drag.sent.is_none_or(|sent| now >= sent + DRAG_EVERY).then(|| moving(drag, now))
    }

    /// The button came up on a drag: a moved window drops, a click on a
    /// title bar focuses its window.
    fn drop(&mut self, now: Instant) -> Vec<Send> {
        let Some(drag) = self.drag.take() else { return Vec::new() };
        if drag.moved {
            let done = Drag { window: drag.window, edges: drag.edges, geometry: drag.shown, pointer: drag.pointer, phase: DragPhase::DONE };
            return vec![(0, InputEvent::Cosmoja(CosmojaInput::Drag(done)))];
        }
        if drag.edges == 0 {
            self.title_click = Some((drag.window, now));
            return vec![(0, InputEvent::Cosmoja(CosmojaInput::Window { window: drag.window, action: WindowAction::FOCUS }))];
        }
        Vec::new()
    }

    fn wheel(&mut self, wheel: Wheel, drawn: &Frame, mirror: &Mirror, now: Instant) -> Vec<Send> {
        let (col, row) = (wheel.pos.col, wheel.pos.row);
        self.pointer = Some((col, row));
        let hit = drawn.hits.at(col, row).map(|at| at.hit);
        let mut revision = 0;
        match hit {
            // Another source's window: its wheel is no input of this source's.
            Some(hit) if hit.source().is_some_and(|source| source != self.source) => return Vec::new(),
            Some(Hit::Pane { pane, .. }) => {
                revision = drawn.drawn.pane(self.pane_key(pane));
                if let Some(state) = mirror.pane(pane)
                    && !state.modes().mouse
                    && !state.modes().alt_screen
                    && wheel.mods & mods::CTRL == 0
                    && wheel.dy != 0
                {
                    // Programs that read the mouse, and full-screen ones,
                    // get the wheel; anywhere else it scrolls the history.
                    self.scroll_by(pane, state, -i64::from(wheel.dy) * WHEEL_ROWS, now);
                    return Vec::new();
                }
            }
            Some(Hit::Overview { .. }) => return Vec::new(),
            _ => {}
        }
        let pos = PointerPos { col, row, px: surface_pixel(wheel.pos, drawn, self.source, mirror) };
        vec![(revision, InputEvent::Scroll(Scroll { pos, dx: wheel.dx, dy: wheel.dy, mods: wheel.mods }))]
    }

    /// Scrolls `pane`'s history by `rows` (negative: back in time), easing
    /// from the row drawn now as the SSH desktop eases a scroll.
    fn scroll_by(&mut self, pane: u32, state: &zydra_proto::mirror::PaneMirror, rows: i64, now: Instant) {
        let scroll = self.scroll.entry(pane).or_default();
        let (top, oldest) = (state.top(), state.first_existing());
        let current = panes::first_row(scroll.anchor, state);
        let first = (i128::from(current) + i128::from(rows)).clamp(i128::from(oldest), i128::from(top)) as u64;
        // From the row drawn now towards the new one.
        let shown = scroll.slide.map_or(current as f64, |slide| slide.position);
        let mut slide = zydra_layout::camera::Tween::settled(shown);
        slide.retarget(first as f64, now);
        slide.tick(now);
        scroll.slide = slide.is_moving().then_some(slide);
        scroll.anchor = (first < top).then_some(first);
        self.scrolling = scroll.slide.is_some().then(|| now + zydra_layout::camera::FRAME_INTERVAL);
    }

    /// The history pages panes need. A scrolled pane first: the rows in
    /// view the mirror lacks, else, while scrolled back, the page above once
    /// its nearest screenful is missing. Then, every [`PREFETCH_EVERY`],
    /// every other pane's history newest first, down to [`PREFETCH_ROWS`],
    /// so a later scroll draws from the mirror without asking. One request
    /// at a time per pane; after a short page the next starts where it
    /// ended (`requestHistory` in `panes.ts`).
    pub fn requests(&mut self, mirror: &Mirror, now: Instant) -> Vec<Send> {
        let mut sends = Vec::new();
        let limit = u64::from(self.history_page.max(1));
        for (pane, scroll) in &mut self.scroll {
            let Some(state) = mirror.pane(*pane) else { continue };
            if scroll.anchor.is_none() || scroll.page.is_some_and(|(at, _)| now.duration_since(at) < PAGE_TIMEOUT) {
                continue;
            }
            let (top, oldest) = (state.top(), state.first_existing());
            let height = u64::from(state.size().rows.max(1));
            let first = panes::first_row(scroll.anchor, state);
            let missing = (0..height).rev().map(|slot| first + slot).find(|index| *index < top && *index >= oldest && state.row(*index).is_none());
            let count = PAGE_ROWS.max(height).min(limit);
            let (mut start, newest) = match missing {
                Some(newest) => ((newest + 1).saturating_sub(count).max(oldest), newest),
                None => {
                    let above = first.saturating_sub(height).max(oldest);
                    if above >= first || state.row(above).is_some() {
                        continue;
                    }
                    (first.saturating_sub(count).max(oldest), first - 1)
                }
            };
            if let Some(resume) = scroll.resume.take()
                && start < resume
                && resume <= newest
            {
                start = resume;
            }
            let count = u16::try_from(newest - start + 1).unwrap_or(u16::MAX);
            sends.push((state.revision(), InputEvent::History(HistoryRequest { pane: *pane, start, count })));
            scroll.page = Some((now, newest));
        }
        if self.prefetch_at.is_some_and(|at| now >= at) {
            self.prefetch_at = Some(now + PREFETCH_EVERY);
            for (pane, state) in mirror.panes() {
                let scroll = self.scroll.entry(pane).or_default();
                if scroll.page.is_some_and(|(at, _)| now.duration_since(at) < PAGE_TIMEOUT) || scroll.prefetch_after.is_some_and(|after| now < after) {
                    continue;
                }
                let top = state.top();
                let floor = top.saturating_sub(PREFETCH_ROWS).max(state.first_existing());
                let Some(newest) = (floor..top).rev().find(|index| state.row(*index).is_none()) else { continue };
                let start = (newest + 1).saturating_sub(PREFETCH_PAGE.min(limit)).max(floor);
                let count = u16::try_from(newest - start + 1).unwrap_or(u16::MAX);
                scroll.resume = None;
                sends.push((state.revision(), InputEvent::History(HistoryRequest { pane, start, count })));
                scroll.page = Some((now, newest));
            }
        }
        sends
    }
}

/// A drag's `MOVING` now.
fn moving(drag: &mut DragState, now: Instant) -> Send {
    drag.pending = false;
    drag.sent = Some(now);
    let moving = Drag { window: drag.window, edges: drag.edges, geometry: drag.shown, pointer: drag.pointer, phase: DragPhase::MOVING };
    (0, InputEvent::Cosmoja(CosmojaInput::Drag(moving)))
}

/// Whether `cell` is on Cosmoja's dock (its shelf's band, and the row the
/// dock rises into while the timeline's sheet is up) or on the timeline's
/// sheet, with nothing else drawn over it: where the pointer raises the
/// sheet over SSH.
fn on_timeline(screen: Screen, mirror: &Mirror, cell: (u16, u16), hit: Option<Hit>) -> bool {
    let (Some(scene), Some(cosmoja)) = (mirror.scene(), mirror.cosmoja().filter(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA)) else {
        return false;
    };
    let sheet = |id: u32| scene.panels.iter().any(|panel| panel.id == id && panel.kind == PanelKind::TIMELINE_SHEET);
    match hit {
        Some(Hit::Dock { .. }) => true,
        Some(Hit::Panel { panel, .. }) => sheet(panel),
        Some(_) => false,
        None if cosmoja.dock.items.is_empty() => false,
        None => {
            let shelf = dock_shelf_rect(screen.cols, screen.rows, cosmoja.dock.items.len());
            let raised = scene.panels.iter().any(|panel| panel.kind == PanelKind::TIMELINE_SHEET);
            let (col, row) = (i32::from(cell.0), i32::from(cell.1));
            let top = shelf.top - i32::from(raised);
            (shelf.left..shelf.left + i32::from(shelf.width)).contains(&col) && (top..shelf.top + i32::from(shelf.height)).contains(&row)
        }
    }
}

/// Where `pos` points in the surface of the pixel window under it, as
/// `PointerPos::px` wants it: the terminal's pixel (DEC 1016) inside the
/// cells the picture fills, scaled to the picture's own size. `None` off a
/// pixel window of `source` (whose mirror `mirror` is) or without pixel
/// reports.
fn surface_pixel(pos: crate::term::input::Pos, drawn: &Frame, source: SourceId, mirror: &Mirror) -> Option<(u32, u32)> {
    let (x, y) = pos.pixel?;
    let (cell_width, cell_height) = (u32::from(drawn.screen.cell_width), u32::from(drawn.screen.cell_height));
    if cell_width == 0 || cell_height == 0 {
        return None;
    }
    let (rect, Hit::Window { source: under, window }) = drawn.hits.area(pos.col, pos.row)? else { return None };
    if under != source {
        return None;
    }
    let (width, height) = mirror.tile(window)?.size();
    if width == 0 || height == 0 || rect.width == 0 || rect.height == 0 {
        return None;
    }
    let along = |at: u32, start: i32, cells: u16, cell: u32, surface: u32| -> u32 {
        let offset = u64::from(at.saturating_sub(start.max(0) as u32 * cell));
        let span = u64::from(cells) * u64::from(cell);
        ((offset * u64::from(surface) / span) as u32).min(surface - 1)
    };
    Some((along(x, rect.left, rect.width, cell_width, width), along(y, rect.top, rect.height, cell_height, height)))
}
