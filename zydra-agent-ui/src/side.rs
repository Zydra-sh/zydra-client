// SPDX-License-Identifier: AGPL-3.0-only
//! The side chat: Alt+Shift+S docks it on the left. Tabs along the top,
//! General first (the desktop-wide session), then the Feed (jobs, their
//! approvals and runs; `feed`) and the run opened from it, then one per
//! window session;
//! the transcript (your messages, the agent's Markdown, folded tool calls,
//! its plan, notes and errors, permission requests with their buttons);
//! the composer at the bottom with the prompt box's keys. A window's tab and
//! its prompt box are one session.
//!
//! Keys while it has the focus: Esc gives the focus back to the windows,
//! PageUp and PageDown scroll, Ctrl+PageUp and Ctrl+PageDown change tabs,
//! Ctrl+C on an empty message stops a running turn; with a permission
//! request open and nothing typed, Tab or the arrows pick an option and
//! Enter answers. A drag on its right edge sets its width, which is kept.
//!
//! The gear at the right of the tabs opens the agent settings in place of
//! the transcript (ZPKM v2 spec 5): the plan's harness, the Model, Memory,
//! Knowledge and Tools slots, Launch for recipes that would fill one, and
//! what to expect of local models. Esc or a tab closes them. A window's
//! tab starts with its chip ("Runs on [Claude Code ▾]"): a click moves
//! that session to the next harness (spec 5.2). With a Memory chosen, an
//! ended turn has Remember.
//!
//! [`SideChat::model`] is the same chat as data (`zydra_proto::chat`) for a
//! client that draws it with widgets of its own, with the same action ids.

use zydra_proto::input::{Key, KeyAction, mods};
use zydra_proto::scene::{Decoration, Role};
use zydra_proto::Rect;

use super::chat::{Chat, Chats};
use crate::gate::{By, Gate, Verdict};
use crate::request::{self, Did};
use super::composer::{Composer, Edit, MAX_LINES};
use crate::wire::Provider;
use crate::{Colors, Drawn};

mod feed;
mod model;
mod settings;
pub use feed::when;

/// The side chat's panel id.
pub const SIDE_PANEL: u32 = 22;
/// Its width when first opened, in columns.
pub const DEFAULT_WIDTH: u16 = 52;
/// The narrowest it is dragged to.
pub const MIN_WIDTH: u16 = 30;
/// Its width as a card for a client that places the windows itself (a
/// window provider): this, or the window's width when narrower, never
/// under [`MIN_WIDTH`] ([`card_width`]).
pub const CARD_WIDTH: u16 = 52;
/// The widest, in percent of the screen.
pub const MAX_SHARE: u16 = 60;

/// The side chat's width as a card beside a window `window_cols` wide.
pub fn card_width(window_cols: u16) -> u16 {
    CARD_WIDTH.min(window_cols).max(MIN_WIDTH)
}
/// Columns of padding inside.
const PAD: u16 = 1;
/// The keys under the chat.
const CHAT_HINTS: [(&str, &str); 3] = [("Enter", "send"), ("Shift+Enter", "line"), ("Esc", "windows")];

/// The kinds of the actions drawn with `zydra-ui` (`zydra_ui::act`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum K {
    /// A tab, by its place.
    Tab = 16,
    /// A tab's close.
    CloseTab,
    /// Stop the shown tab's running turn.
    Stop,
    /// The gear: the settings open or close.
    Gear,
    /// On a phone, the chip back to the window (the chat goes).
    Back,
    /// A settings dropdown opens its menu: by row.
    Pick,
    /// A menu row other than the chosen one: row and choice.
    Choice,
    /// The chosen menu row: the menu closes.
    Keep,
    /// The Model slot's runner: OpenCode, Hermes.
    Runner,
    /// A Tools provider's switch.
    Tool,
    /// Launch an offered recipe.
    Launch,
    /// The passkey threshold's segment.
    Passkey,
    /// The Feed: a card's Approve and Reject.
    Approve,
    Reject,
    /// A job's Run.
    RunNow,
    /// A run (or a request that ran) opens.
    OpenRun,
    /// A job's row: its newest run opens.
    Job,
    /// A window session's harness chip: the next harness.
    Chip,
    /// A demo's example: opens or folds.
    Example,
    /// The sign-in line's harness switch, its Sign in and Install.
    Harness,
    SignIn,
    Install,
    /// Keep the ended turn in the Memory slot.
    Remember,
}

impl K {
    const ALL: [K; 23] = [K::Tab, K::CloseTab, K::Stop, K::Gear, K::Back, K::Pick, K::Choice, K::Keep, K::Runner, K::Tool, K::Launch, K::Passkey, K::Approve, K::Reject, K::RunNow, K::OpenRun, K::Job, K::Chip, K::Example, K::Harness, K::SignIn, K::Install, K::Remember];

    fn of(kind: u8) -> Option<K> {
        Self::ALL.into_iter().find(|k| *k as u8 == kind)
    }
}

fn answered(did: Option<Did>) -> Outcome {
    match did {
        Some(Did::Answer(answer)) => Outcome::Answer(answer),
        Some(Did::Changed) => Outcome::Redraw,
        None => Outcome::Ignored,
    }
}

/// The chat's scroll region.
fn chat_key() -> u64 {
    zydra_ui::key(&["side", "chat"])
}

/// The example feed a demo's General tab shows (spec 4.9): what a feed
/// of a signed-in agent looks like, every item marked Example. Nothing in
/// it is anyone's live output.
pub const EXAMPLES: [(&str, &str); 3] = [
    (
        "Morning digest",
        "**3 pull requests** wait for your review. The nightly build failed at 04:12 in `cargo test` (2 tests); the log is in `~/ci/nightly.log`. Your calendar has a call at 10:00 and nothing after 16:00.",
    ),
    (
        "Server updated, rewind point kept",
        "nginx on `web-1` went from 1.27 to 1.29 and the site answers again. The timeline keeps the point **before nginx update**, so one click takes the machine back.",
    ),
    ("Flights compared", "```\nOption  Leaves  Stops  Price\nA       07:40   0      145\nB       11:15   1       98\nC       18:30   0      160\n```\nB is the cheapest; A arrives before your 13:00 meeting."),
];

/// Which session a tab shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tab {
    General,
    /// The jobs, their approvals and runs (ZPKM v2 spec 7).
    Feed,
    /// A run's transcript, by run id, with a reply line.
    Run(String),
    /// A window's session, by agentd's window id (`agent::window_id`).
    Window(String),
}

/// What a key or a click in the side chat asks the desktop to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Redraw,
    /// Send this message on the shown tab.
    Send(String),
    Answer(crate::gate::Answer),
    /// Stop the shown tab's running turn.
    Cancel,
    /// End the session of this tab (its close).
    Close(Tab),
    /// Give the focus back to the windows.
    Unfocus,
    /// A phone's chip back to the window: the side chat goes.
    Hide,
    /// Open a terminal that installs the harness's adapter
    /// (`context::install_command`).
    Install,
    /// Open a terminal that signs the harness in.
    SignIn,
    /// New sessions use the other harness.
    SwitchHarness,
    /// Save offered file `id` on this computer.
    Download(u64),
    /// Example `index` of the feed opened, for the first time.
    Example(usize),
    /// The slots as chosen now: the desktop tells agentd.
    SetSlots(crate::wire::Slots),
    /// The shown tab's session moves to this harness (claude, codex, or
    /// `model`: the Model slot's runner).
    Switch(String),
    /// Keep the shown tab's last turn in the Memory slot.
    Remember,
    /// Launch this recipe (it would fill a slot).
    Launch(String),
    /// Approve this job as shown: the desktop keeps it with its approved
    /// hashes and sends agentd the whole set.
    Approve(crate::gate::Approval),
    /// Reject job `job` at `hash`: its card goes, nothing runs.
    Reject { job: String, hash: String },
    /// Run this job now.
    RunNow(String),
    /// A reply on a run's tab: the next prompt of its job's session.
    Reply { run: String, text: String },
    /// Phone approvals of job requests at this risk level or above ask for
    /// your passkey: 0 everything, 5 never (ZPKM v2 spec 7.1). The desktop
    /// keeps it and sets [`SideChat::passkey_from`].
    PasskeyFrom(u8),
    /// Fetch remote picture `src` of `session`: its Load was clicked.
    LoadMedia { session: String, src: String },
}

/// The tab that shows session `session`: a job's session shows as its
/// newest run, a window's as its window, General as General.
pub fn tab_of(chats: &Chats, session: &str) -> Option<Tab> {
    let chat = chats.get(session)?;
    Some(match chat.window.as_deref() {
        None => Tab::General,
        Some(window) if crate::wire::job_of_window(window).is_some() => Tab::Run(chats.runs.iter().find(|run| run.session == session)?.id.clone()),
        Some(window) => Tab::Window(window.to_owned()),
    })
}

/// The side chat while it is docked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideChat {
    pub tab: Tab,
    /// Tabs of windows that have no session yet, kept until they do or
    /// close.
    pending: Vec<String>,
    /// It takes the keys.
    pub focused: bool,
    pub composer: Composer,
    /// The option Enter answers, and what was shown of the open request (or
    /// of the jobs that wait).
    picked: request::Picked,
    gate: Gate,
    /// A demo: the General tab shows the example feed while its session
    /// has nothing to show.
    pub example: bool,
    /// The agent settings show instead of the transcript.
    pub settings: bool,
    /// The example items opened.
    opened: Vec<usize>,
    /// A phone shows it (ZPKM v2 spec 4.5): full screen, its tabs as chips
    /// on as many rows as they take, a chip back to the window first.
    pub phone: bool,
    /// It floats over the windows (the hot corner's, not pinned): a
    /// raised ground and a hairline down its right edge in its cells, so
    /// it reads as lying over them in every tier.
    pub floating: bool,
    /// The desktop's passkey threshold for phone approvals (0 to 5), shown
    /// as the settings' "Passkey for" row; `None` shows no row (a desktop
    /// that no phone approves for).
    pub passkey_from: Option<u8>,
    /// Focus, scroll and the open menu of what `zydra-ui` draws.
    ui: zydra_ui::UiState,
    /// The picture opened full size over the windows: session and src.
    pub viewing: Option<(String, String)>,
}

/// A tab as drawn: its session (if any), what it says.
struct Shown {
    tab: Tab,
    label: String,
}

impl SideChat {
    pub fn open(tab: Tab) -> Self {
        let pending = match &tab {
            Tab::Window(id) => vec![id.clone()],
            Tab::General | Tab::Feed | Tab::Run(_) => Vec::new(),
        };
        Self { tab, pending, focused: true, composer: Composer::default(), picked: request::Picked::default(), gate: Gate::default(), example: false, settings: false, opened: Vec::new(), phone: false, floating: false, passkey_from: None, ui: zydra_ui::UiState::default(), viewing: None }
    }

    /// The agent settings, from the desktop's Settings (spec 5): the focus
    /// on its first control.
    pub fn open_settings(&mut self) {
        self.settings = true;
        self.focused = true;
        self.ui.focus = Some(zydra_ui::act(K::Pick as u8, 0));
        self.ui.menu = None;
        self.ui.reset_scroll(settings::scroll_key());
    }

    fn close_settings(&mut self) {
        self.settings = false;
        self.ui.focus = None;
        self.ui.menu = None;
    }

    /// Shows `tab`, adding it when it has no session yet.
    pub fn show(&mut self, tab: Tab) {
        if let Tab::Window(id) = &tab
            && !self.pending.contains(id)
        {
            self.pending.push(id.clone());
        }
        if self.tab != tab {
            self.tab = tab;
            self.ui.reset_scroll(chat_key());
            self.ui.focus = None;
            self.picked = request::Picked::default();
        }
        if self.settings {
            self.close_settings();
        }
    }

    /// The session the shown tab is.
    pub fn chat<'c>(&self, chats: &'c Chats) -> Option<&'c Chat> {
        match &self.tab {
            Tab::General => chats.chats.iter().find(|chat| chat.window.is_none()),
            Tab::Feed => None,
            Tab::Run(run) => chats.run_chat(run),
            Tab::Window(id) => chats.by_window(id),
        }
    }

    /// General, the Feed (with its waiting approvals counted) and the run
    /// open from it, then every window session and pending window tab, in
    /// the order they came; `title` names a window that is open (else it
    /// is shown closed).
    fn tabs(&self, chats: &Chats, title: &dyn Fn(&str) -> Option<String>) -> Vec<Shown> {
        let feed = if chats.approvals.is_empty() { "Feed".to_owned() } else { format!("Feed ({})", chats.approvals.len()) };
        let mut tabs = vec![Shown { tab: Tab::General, label: "General".into() }, Shown { tab: Tab::Feed, label: feed }];
        if let Tab::Run(run) = &self.tab {
            let label = chats.run(run).and_then(|run| chats.job(&run.job)).map_or_else(|| "Run".to_owned(), |job| job.title.clone());
            tabs.push(Shown { tab: self.tab.clone(), label });
        }
        let mut ids: Vec<String> = chats.chats.iter().filter_map(|chat| chat.window.clone()).filter(|window| crate::wire::job_of_window(window).is_none()).collect();
        for id in &self.pending {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        for id in ids {
            let label = match title(&id) {
                Some(title) => title,
                None => {
                    let stored = chats.by_window(&id).map_or_else(String::new, |chat| chat.title.clone());
                    format!("{stored} (closed)")
                }
            };
            tabs.push(Shown { tab: Tab::Window(id), label });
        }
        tabs
    }

    /// A window closed with no session: its pending tab goes.
    pub fn forget(&mut self, id: &str) {
        self.pending.retain(|pending| pending != id);
        if self.tab == Tab::Window(id.to_owned()) {
            self.tab = Tab::General;
        }
    }

    /// The session behind `tab` was closed: back to General.
    pub fn closed(&mut self, tab: &Tab) {
        if let Tab::Window(id) = tab {
            self.pending.retain(|pending| pending != id);
        }
        if &self.tab == tab {
            self.tab = Tab::General;
            self.ui.reset_scroll(chat_key());
        }
    }

    fn step_tab(&mut self, chats: &Chats, title: &dyn Fn(&str) -> Option<String>, forward: bool) -> Outcome {
        let tabs = self.tabs(chats, title);
        let at = tabs.iter().position(|shown| shown.tab == self.tab).unwrap_or(0);
        let next = if forward { (at + 1) % tabs.len() } else { (at + tabs.len() - 1) % tabs.len() };
        self.show(tabs[next].tab.clone());
        Outcome::Redraw
    }

    pub fn key(&mut self, key: &Key, chats: &Chats, title: &dyn Fn(&str) -> Option<String>) -> Outcome {
        if key.action == KeyAction::Release {
            return Outcome::Ignored;
        }
        let ctrl = key.mods & mods::CTRL != 0;
        match key.key.as_str() {
            "Escape" if key.mods == 0 && self.viewing.is_some() => {
                self.viewing = None;
                return Outcome::Redraw;
            }
            "PageUp" if ctrl => return self.step_tab(chats, title, false),
            "PageDown" if ctrl => return self.step_tab(chats, title, true),
            _ => {}
        }
        // The settings and the Feed: Tab and the arrows move the focus,
        // Enter and Space press, Esc closes a menu, then the settings (or
        // takes the focus off the Feed's controls), then gives the keys
        // back to the windows.
        if self.settings || self.tab == Tab::Feed {
            let region = if self.settings { settings::scroll_key() } else { feed::scroll_key() };
            return match self.ui.nav(key) {
                zydra_ui::Nav::Activate(id) => self.act(id, By::Key(key.action), chats, title),
                zydra_ui::Nav::Moved => Outcome::Redraw,
                zydra_ui::Nav::Escape if self.settings => {
                    self.close_settings();
                    Outcome::Redraw
                }
                zydra_ui::Nav::Escape => match self.ui.focus.take() {
                    Some(_) => Outcome::Redraw,
                    None => Outcome::Unfocus,
                },
                zydra_ui::Nav::Ignored => {
                    if !self.settings
                        && let Some(clicked) = feed::shortcut(key, self.ui.focus, chats, &self.gate)
                    {
                        return self.feed_clicked(clicked, By::Key(key.action), chats);
                    }
                    match key.key.as_str() {
                        "PageUp" | "PageDown" if key.mods == 0 => {
                            self.ui.scroll_by(region, if key.key == "PageUp" { -10 } else { 10 });
                            Outcome::Redraw
                        }
                        _ => Outcome::Ignored,
                    }
                }
            };
        }
        let chat = self.chat(chats);
        if self.composer.is_empty()
            && let Some(did) = request::key(&self.gate, &mut self.ui, &mut self.picked, chat, key)
        {
            return answered(Some(did));
        }
        match key.key.as_str() {
            "Escape" if key.mods == 0 => return Outcome::Unfocus,
            "PageUp" | "PageDown" if key.mods == 0 => {
                request::scroll(&mut self.ui, chat_key(), if key.key == "PageUp" { 10 } else { -10 });
                return Outcome::Redraw;
            }
            "c" | "C" if ctrl && self.composer.is_empty() && chat.is_some_and(Chat::running) => return Outcome::Cancel,
            _ => {}
        }
        match self.composer.key(key) {
            Edit::Changed => Outcome::Redraw,
            Edit::Send(text) => {
                self.ui.reset_scroll(chat_key());
                match &self.tab {
                    Tab::Run(run) => Outcome::Reply { run: run.clone(), text },
                    _ => Outcome::Send(text),
                }
            }
            Edit::Unchanged => Outcome::Ignored,
        }
    }

    pub fn text(&mut self, text: &str) -> Outcome {
        if self.tab == Tab::Feed || self.settings {
            return Outcome::Ignored;
        }
        match self.composer.insert(text) {
            Edit::Unchanged => Outcome::Ignored,
            _ => Outcome::Redraw,
        }
    }

    /// Screen `viewer` is in place: drawings and presses are its from here on.
    /// See [`Gate::screen`].
    pub fn screen(&self, viewer: u32, watches: bool, waited: bool) {
        self.gate.screen(viewer, watches, waited);
    }

    /// When it next looks different by itself: a request, or a job, can be
    /// allowed.
    pub fn next_change(&self) -> Option<std::time::Instant> {
        self.gate.next_change()
    }

    /// The wheel over the side chat: up is positive.
    pub fn wheel(&mut self, lines: i32) -> Outcome {
        match (self.settings, &self.tab) {
            (true, _) => self.ui.scroll_by(settings::scroll_key(), -lines),
            (false, Tab::Feed) => self.ui.scroll_by(feed::scroll_key(), -lines),
            (false, _) => request::scroll(&mut self.ui, chat_key(), lines),
        }
        Outcome::Redraw
    }

    fn feed_clicked(&mut self, clicked: feed::Clicked, by: By, chats: &Chats) -> Outcome {
        match clicked {
            feed::Clicked::Approve(index) => {
                let Some(card) = chats.approvals.get(index) else { return Outcome::Ignored };
                let schedule = feed::schedule(chats, card);
                match self.gate.approve(by, card, schedule) {
                    Ok(approval) => Outcome::Approve(approval),
                    Err(verdict) => {
                        let ticket = self.gate.job(card, schedule);
                        match self.gate.drawn(ticket) {
                            // The jobs that wait are the first thing there.
                            None if self.ui.scroll(feed::scroll_key()) > 0 => self.ui.scroll_to(feed::scroll_key(), 0),
                            None => request::page(&self.gate, &mut self.ui, feed::scroll_key(), ticket),
                            Some(_) if verdict == Verdict::Unread => request::page(&self.gate, &mut self.ui, feed::scroll_key(), ticket),
                            Some(_) => {}
                        }
                        Outcome::Redraw
                    }
                }
            }
            feed::Clicked::Outcome(Outcome::Reject { .. }) if self.gate.watched() => Outcome::Ignored,
            feed::Clicked::Outcome(outcome) => outcome,
            feed::Clicked::Open(run) => {
                self.show(Tab::Run(run));
                self.focused = true;
                Outcome::Redraw
            }
        }
    }

    pub fn action(&mut self, action: u32, chats: &Chats, title: &dyn Fn(&str) -> Option<String>) -> Outcome {
        // What the id names is what was drawn under the click.
        self.act(action, By::Click { tag: 0, mask: 0 }, chats, title)
    }

    fn act(&mut self, action: u32, by: By, chats: &Chats, title: &dyn Fn(&str) -> Option<String>) -> Outcome {
        let (kind, index) = zydra_ui::split(action);
        if let Some(kind) = K::of(kind) {
            self.focused = true;
            return match kind {
                K::Tab => match self.tabs(chats, title).into_iter().nth(index) {
                    Some(shown) => {
                        self.show(shown.tab);
                        Outcome::Redraw
                    }
                    None => Outcome::Ignored,
                },
                K::CloseTab => match self.tabs(chats, title).into_iter().nth(index) {
                    // A run's tab closes back to the Feed; its session goes on.
                    Some(Shown { tab: Tab::Run(_), .. }) => {
                        self.show(Tab::Feed);
                        Outcome::Redraw
                    }
                    Some(shown) => Outcome::Close(shown.tab),
                    None => Outcome::Ignored,
                },
                K::Stop => Outcome::Cancel,
                K::Gear => {
                    if self.settings {
                        self.close_settings();
                    } else {
                        self.open_settings();
                    }
                    Outcome::Redraw
                }
                K::Back => Outcome::Hide,
                K::Pick => {
                    self.ui.focus = Some(action);
                    self.ui.open_menu(action, settings::lit_on_open(index, chats, ""));
                    Outcome::Redraw
                }
                K::Keep => {
                    self.ui.menu = None;
                    Outcome::Redraw
                }
                K::Choice | K::Runner | K::Tool | K::Launch | K::Passkey => {
                    self.ui.menu = None;
                    if kind != K::Choice {
                        self.ui.focus = Some(action);
                    }
                    settings::clicked(kind as u8, index, chats).unwrap_or(Outcome::Redraw)
                }
                K::Approve | K::Reject | K::RunNow | K::OpenRun | K::Job => {
                    self.ui.focus = Some(action);
                    feed::clicked(kind as u8, index, chats, &self.gate).map_or(Outcome::Ignored, |clicked| self.feed_clicked(clicked, by, chats))
                }
                K::Chip => match self.chat(chats) {
                    Some(chat) => Outcome::Switch(next_harness(&chat.harness, chats)),
                    None => Outcome::Ignored,
                },
                K::Example => {
                    if let Some(at) = self.opened.iter().position(|opened| *opened == index) {
                        self.opened.remove(at);
                        return Outcome::Redraw;
                    }
                    self.opened.push(index);
                    Outcome::Example(index)
                }
                K::Harness => Outcome::SwitchHarness,
                K::SignIn => Outcome::SignIn,
                K::Install => Outcome::Install,
                K::Remember => Outcome::Remember,
            };
        }
        match crate::transcript::clicked(action) {
            Some(crate::transcript::Act::Toggle(entry)) => match self.chat(chats).and_then(|chat| chat.entries.get(entry)) {
                Some(crate::chat::Entry::Tool { tool }) => {
                    self.ui.toggle(crate::transcript::tool_key(&tool.id));
                    Outcome::Redraw
                }
                _ => Outcome::Ignored,
            },
            Some(crate::transcript::Act::Option { tag, option }) => {
                let chat = match &self.tab {
                    Tab::Feed => None,
                    Tab::General => chats.chats.iter().find(|chat| chat.window.is_none()),
                    Tab::Run(run) => chats.run_chat(run),
                    Tab::Window(id) => chats.by_window(id),
                };
                answered(request::click(&self.gate, &mut self.ui, &mut self.picked, chat, tag, option))
            }
            Some(crate::transcript::Act::Download(id)) => Outcome::Download(id),
            Some(crate::transcript::Act::Media(entry, n)) => match self.chat(chats).and_then(|chat| crate::rich_view::clicked(chat, entry, n)) {
                Some(crate::rich_view::Clicked::Load { session, src }) => Outcome::LoadMedia { session, src },
                Some(crate::rich_view::Clicked::Open { session, src }) => {
                    self.viewing = Some((session, src));
                    self.focused = true;
                    Outcome::Redraw
                }
                Some(crate::rich_view::Clicked::Toggle { src }) => {
                    self.ui.toggle(crate::rich_view::paused_key(&src));
                    Outcome::Redraw
                }
                None => Outcome::Ignored,
            },
            None => Outcome::Ignored,
        }
    }

    /// The docked panel in `rect`, on `zydra-ui`: the header with the
    /// tabs (or the settings' own), the page shown (the chat, the Feed or
    /// the settings, each scrolled on its own), the composer on a chat's
    /// tab, and the keys.
    pub fn draw(&self, colors: &Colors, rect: Rect, chats: &Chats, title: &dyn Fn(&str) -> Option<String>, harness: &str, sign_in: Option<&(String, String)>) -> Drawn {
        use zydra_ui::layout::*;
        use zydra_ui::{St, act, parts};
        // Floating, every layer sits one step up: the ground is raised.
        let lifted;
        let t = if self.floating {
            lifted = zydra_ui::Theme { base: colors.ui.raised, raised: colors.ui.lifted, ..colors.ui };
            &lifted
        } else {
            &colors.ui
        };
        let cx = parts::Cx { t, ui: &self.ui };
        let width = rect.width.max(4);
        let height = rect.height.max(4);
        let inner = width.saturating_sub(2 * PAD + 1);
        let chat = self.chat(chats);
        let mut overlays = Vec::new();
        let head = if self.settings {
            let close = click(act(K::Gear as u8, 0), Role::CANCEL, line(vec![sp(" \u{00D7} ", St::fg(t.muted))]));
            parts::header(t, "\u{2699} Settings", line(vec![sp("Agent", St::fg(t.muted))]), close)
        } else {
            self.header(cx, chats, title, chat.is_some_and(Chat::running))
        };
        let mut items = vec![auto(head), px(1, gap(1))];
        let hints: &[(&str, &str)] = if self.settings {
            let (page, menu) = settings::page(cx, chats, harness, self.passkey_from, inner);
            overlays = menu;
            items.push(fill(page));
            items.push(px(1, gap(1)));
            &settings::HINTS
        } else if self.tab == Tab::Feed {
            items.push(fill(feed::page(cx, chats, &self.gate)));
            items.push(px(1, gap(1)));
            &feed::HINTS
        } else {
            let body = self.chat_page(cx, chats, harness, sign_in);
            items.push(fill(Box::new(crate::transcript::turn(cx, body, chat_key(), chat, &self.gate, &self.picked))));
            items.push(px(1, gap(1)));
            if let Some(chat) = chat.filter(|chat| chat.running()) {
                items.push(px(1, crate::transcript::working(cx, chat, "Ctrl+C")));
                items.push(px(1, gap(1)));
            }
            items.push(auto(self.composer_box(t, chats, title, harness, inner)));
            &CHAT_HINTS
        };
        items.push(px(1, parts::hints(t, hints)));
        let tree = frame(col(items)).pad(0, PAD + 1, 0, PAD).el();
        let mut surface = paint(tree.as_ref(), &overlays, width, height, t.text, t.base);
        self.ui.painted(&surface);
        // The right edge: one hairline between the chat and the windows; a
        // floating chat draws it in its cells, as a pinned one's seam is
        // the dock's.
        let seams = if self.floating {
            for y in 0..i32::from(height) {
                surface.put(i32::from(width) - 1, y, "\u{2502}", St::on(t.hairline, t.base), 1);
            }
            Vec::new()
        } else {
            vec![Decoration::Seam { col: width - 1, top: 0, bottom: height, color: colors.hairline }]
        };
        let painted = surface.lower();
        // The answers' pictures, where the chat shows them, docked or
        // floating.
        let pictures = if self.settings || self.tab == Tab::Feed { Vec::new() } else { crate::rich_view::pictures(&painted.pictures, chat, &self.ui) };
        let mut drawn = Drawn::painted(SIDE_PANEL, Rect { width, height, ..rect }, painted, seams, colors);
        drawn.pictures = pictures;
        self.gate.drew(&drawn.seen);
        drawn.gate = self.gate.clone();
        drawn
    }

    /// The picture opened full size, over `area` (the windows); Esc
    /// closes it.
    pub fn viewer(&self, colors: &Colors, area: Rect, chats: &Chats) -> Option<Drawn> {
        let (session, src) = self.viewing.as_ref()?;
        let chat = chats.get(session)?;
        let media = chat.media.get(src).filter(|media| media.state == crate::wire::MediaState::Ready)?;
        let caption = chat.entries.iter().filter_map(|entry| match entry {
            crate::chat::Entry::Agent { text } => crate::rich_view::media_refs(text).into_iter().find(|found| found.src == *src),
            _ => None,
        }).next().map(|found| found.caption).filter(|caption| !caption.is_empty()).unwrap_or_else(|| src.clone());
        Some(crate::rich_view::viewer(colors, area, media, &caption))
    }

    /// The header: the Agent segment, the tabs as chips (on a phone after
    /// a chip back to the window, wrapping onto more rows; beside the
    /// windows on one row, the last cut), Stop while a turn runs, the gear.
    fn header<'a>(&self, cx: zydra_ui::parts::Cx<'a>, chats: &Chats, title: &dyn Fn(&str) -> Option<String>, running: bool) -> zydra_ui::El<'a> {
        use zydra_ui::layout::*;
        use zydra_ui::{St, act, parts};
        let t = cx.t;
        let group = act(K::Tab as u8, 0);
        let mut chips: Vec<zydra_ui::El<'a>> = Vec::new();
        if self.phone {
            chips.push(click(act(K::Back as u8, 0), Role::PLAIN, line(vec![sp(" \u{2039} Window ", St::fg(t.accent).bold())])));
        }
        for (index, shown) in self.tabs(chats, title).into_iter().enumerate() {
            let closable = matches!(shown.tab, Tab::Window(_) | Tab::Run(_));
            let label: String = if shown.label.chars().count() > 18 { shown.label.chars().take(17).chain(['\u{2026}']).collect() } else { shown.label.clone() };
            let close = closable.then(|| act(K::CloseTab as u8, index));
            chips.push(parts::tab(cx, &label, shown.tab == self.tab, act(K::Tab as u8, index), close, group));
        }
        let mut items = Vec::new();
        if self.phone {
            items.push(fill(Box::new(Flow { items: chips, gap: 0 }) as zydra_ui::El<'a>));
        } else {
            let seg = St { bold: true, ..St::on(t.segment_text, t.segment) };
            items.push(auto(line(vec![sp(" Agent ", seg), sp(parts::ARROW, St::on(t.segment, t.base))])));
            items.push(auto(hgap(1)));
            items.push(fill(row(chips.into_iter().map(auto).collect())));
        }
        if running {
            items.push(auto(click(act(K::Stop as u8, 0), Role::DANGER, line(vec![sp(" \u{25A0} Stop", St::fg(t.danger))]))));
        }
        items.push(auto(click(act(K::Gear as u8, 0), Role::PLAIN, line(vec![sp(" \u{2699}", St::fg(t.muted))]))));
        row(items)
    }

    /// What the composer shows while it is empty.
    fn placeholder(&self, chats: &Chats, title: &dyn Fn(&str) -> Option<String>, harness: &str) -> String {
        match &self.tab {
            Tab::General | Tab::Feed => format!("Message {harness} about this desktop"),
            Tab::Run(run) => format!("Reply to {}", chats.run(run).and_then(|run| chats.job(&run.job)).map_or("this run", |job| job.title.as_str())),
            Tab::Window(id) => format!("Ask {harness} about {}", title(id).unwrap_or_else(|| "this window".into())),
        }
    }

    /// The composer of a chat's tab, with the caret while the chat has the
    /// keys.
    fn composer_box(&self, t: &zydra_ui::Theme, chats: &Chats, title: &dyn Fn(&str) -> Option<String>, harness: &str, inner: u16) -> zydra_ui::El<'static> {
        use zydra_ui::layout::sp;
        use zydra_ui::parts::Composer as Box_;
        let placeholder = self.placeholder(chats, title, harness);
        let (lines, (col, line_index)) = self.composer.layout(Box_::text_width(inner));
        let shown = lines.len().clamp(1, MAX_LINES);
        let first = (line_index + 1).saturating_sub(shown);
        let caret = (self.focused && self.ui.focus.is_none_or(|focus| matches!(crate::transcript::clicked(focus), Some(crate::transcript::Act::Option { .. })))).then(|| (col, (line_index - first) as u16));
        let who = vec![sp(harness.to_owned(), zydra_ui::St::fg(t.accent).bold())];
        // How full the context is and what it cost, muted, as the agent last said.
        let right = self.chat(chats).and_then(crate::chat::Chat::usage_words).map(|words| vec![sp(words, zydra_ui::St::fg(t.muted))]).unwrap_or_default();
        Box::new(Box_ { t: *t, lines: lines.into_iter().skip(first).take(shown).collect(), placeholder, caret, who, right })
    }

    /// A chat's tab: a window session's harness chip, a demo's example
    /// feed, the sign-in line, the transcript, Remember after an ended turn,
    /// or a hint while there is nothing yet.
    fn chat_page<'a>(&self, cx: zydra_ui::parts::Cx<'a>, chats: &'a Chats, harness: &str, sign_in: Option<&(String, String)>) -> zydra_ui::El<'a> {
        use zydra_ui::layout::*;
        use zydra_ui::parts::{self, Kind};
        use zydra_ui::{St, act};
        let t = cx.t;
        let chat = self.chat(chats);
        let mut items: Vec<(Sz, zydra_ui::El<'a>)> = Vec::new();
        // A window's session: its harness first, a click moves it on.
        if let (Tab::Window(_), Some(chat)) = (&self.tab, chat) {
            let chip = parts::dropdown(cx, super::context::label_of(&chat.harness), "", act(K::Chip as u8, 0));
            items.push(auto(row(vec![auto(line(vec![sp("Runs on ", St::fg(t.muted))])), auto(chip)])));
            items.push(auto(gap(1)));
        }
        // A demo's General tab with nothing of its own: the example feed,
        // each item marked, a click opening it; the sign-in line follows.
        if self.example && self.tab == Tab::General && chat.is_none_or(|chat| chat.entries.is_empty()) {
            for (index, (head, text)) in EXAMPLES.iter().enumerate() {
                let open = self.opened.contains(&index);
                let id = act(K::Example as u8, index);
                let top = row(vec![
                    auto(line(vec![sp(if open { "\u{25BE} " } else { "\u{25B8} " }, St::fg(t.muted))])),
                    auto(parts::badge(t, "Example", t.accent, t.raised)),
                    auto(hgap(1)),
                    fill(line(vec![sp(*head, St::fg(t.text).bold())])),
                ]);
                let mut card = vec![auto(control(id, act(K::Example as u8, 0), Role::ROW, top))];
                if open {
                    card.push(auto(frame(zydra_ui::markdown::render(t, text)).pad(0, 0, 0, 2).el()));
                }
                items.push(auto(parts::card(t, t.accent, col(card))));
                items.push(auto(gap(1)));
            }
        }
        // Not signed in, or no adapter: the sign-in line first, with the
        // harness as a switch between the ones this machine can run.
        if let Some((state, label)) = sign_in.filter(|(state, _)| state == "unauthenticated" || state == "missing") {
            let switch = parts::dropdown(cx, harness, "", act(K::Harness as u8, 0));
            let (words, kind) = if state == "unauthenticated" { ("Sign in", K::SignIn) } else { ("Install", K::Install) };
            let body = col(vec![
                auto(row(vec![auto(line(vec![sp("Sign in with ", St::fg(t.text))])), auto(switch)])),
                auto(para(vec![sp(label.clone(), St::fg(t.muted).italic())])),
                auto(gap(1)),
                auto(row(vec![auto(parts::button(cx, words, Kind::Primary, act(kind as u8, 0), act(kind as u8, 0)))])),
            ]);
            items.push(auto(parts::card(t, t.warning, body)));
            items.push(auto(gap(1)));
        }
        match chat {
            Some(chat) if !chat.entries.is_empty() => {
                items.push(auto(crate::transcript::list(cx, chat, 0)));
                // An ended turn, with a Memory chosen: Remember keeps it there.
                if !chat.running() && matches!(chat.entries.last(), Some(crate::chat::Entry::End { .. })) && chats.slots.as_ref().is_some_and(|(slots, _)| slots.memory.is_some()) {
                    items.push(auto(gap(1)));
                    items.push(auto(row(vec![auto(parts::button(cx, "Remember", Kind::Plain, act(K::Remember as u8, 0), act(K::Remember as u8, 0)))])));
                }
            }
            _ if items.is_empty() => {
                let hint = match self.tab {
                    Tab::General => format!("Ask {harness} anything about this desktop."),
                    Tab::Feed => String::new(),
                    Tab::Run(_) => "This run's session has ended.".to_owned(),
                    Tab::Window(_) => "Ask about this window. It is sent as context once, when you press Enter.".to_owned(),
                };
                items.push(auto(para(vec![sp(hint, St::fg(t.muted).italic())])));
            }
            _ => {}
        }
        Box::new(Col { items, gap: 0 })
    }
}

/// The slots the settings show as dropdowns, by row: label and slot
/// name (Tools are switches of their own).
const SLOT_ROWS: [(&str, &str); 3] = [("Model", "model"), ("Memory", "memory"), ("Knowledge", "knowledge")];

/// Words under the slots about local models (spec 5.3).
const LOCAL_MODELS: &str = "Local models below about 30B parameters call tools poorly. Keep your plan for work on the desktop and use a local model for private questions.";

/// The recipes offered with Launch: the desktop's offers not running now.
fn offered(chats: &Chats) -> Vec<&Provider> {
    let running: &[Provider] = chats.slots.as_ref().map_or(&[], |(_, providers)| providers.as_slice());
    chats.offered.iter().filter(|offer| !running.iter().any(|provider| provider.recipe == offer.recipe)).collect()
}

/// The harness after `current` on a window tab's chip: Claude Code, Codex,
/// then the Model slot's runner while a model is chosen and runs.
fn next_harness(current: &str, chats: &Chats) -> String {
    let model = chats.slots.as_ref().is_some_and(|(slots, providers)| {
        slots.model.as_ref().is_some_and(|chosen| providers.iter().any(|provider| provider.slot == "model" && &provider.recipe == chosen))
    });
    let mut choices = vec!["claude", "codex"];
    if model {
        choices.push("model");
    }
    let current = if matches!(current, "opencode" | "hermes") { "model" } else { current };
    let at = choices.iter().position(|choice| *choice == current);
    choices[at.map_or(0, |at| (at + 1) % choices.len())].to_owned()
}

/// The passkey threshold's choices: Everything, Risk 3 and up,
/// Destructive only, Never.
const PASSKEY_CHOICES: [u8; 4] = [0, 3, 4, 5];
const PASSKEY_NOTE: &str = "A phone approves a job's request below this level with a tap and asks for your passkey at it. Risk 3 may send data off this machine; risk 4 is destructive or can't be undone.";
const PASSKEY_NEVER: &str = "Phones approve every job request with a tap, even ones that delete files or send mail as you. Anyone holding your signed-in phone can approve them.";

#[cfg(test)]
mod tests;
