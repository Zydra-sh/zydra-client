// SPDX-License-Identifier: AGPL-3.0-only
//! Sources (ZPKM v2 spec 8.1, 5a): the client keeps several desktops
//! connected and shows one. A source is the local desktop, a machine of
//! the user's own (`zydra ssh HOST`'s path) or a cloud desktop; they come
//! from `config.toml`'s `[[source]]` tables ([`parse`]) plus the one the
//! client was started with, which comes first.
//!
//! [`Sources`] holds what the app keeps of each hidden source (`H`, its
//! connection and view state) and what the client says about all of
//! them: whether each is connected or dropped, its unread notifications,
//! the picker (the Zydra menu's "Sources", [`Sources::open_picker`]) and
//! the toasts for hidden sources' notifications. Alt+Shift+D
//! ([`is_chord`]) shows the next source.
//!
//! What a source shows never crosses to another (spec 8.4): input goes
//! to the shown source alone, a hidden source's clipboard copies are
//! dropped (the app), and its notifications are drawn by the client under
//! the name the user gave the source in `config.toml`, never under one the
//! source sends.

use std::time::{Duration, Instant};

use toml_edit::{Item, Table};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use zydra_desktop_paint::cells::over;
use zydra_desktop_paint::status::panel_base;
use zydra_proto::Rect;
use zydra_proto::input::{Button, Key, KeyAction, PointerAction, mods};
use zydra_proto::scene::Notification;

use crate::cli::{Args, DEFAULT_HOST, DEFAULT_SESSION, Desk, LOCAL_BUILT, Remote, Target};
use crate::frame::{Cell, CellText, Frame, ImageStore, Rgb};
use crate::local::notify;
use crate::side::{self, Card, Hint, Look, Placed, Side};
use crate::term::input::Event;
use crate::term::profile::NotifySupport;

/// `config.toml`'s key for the sources: `[[source]]`.
pub const CONFIG_KEY: &str = "source";
/// The most sources the picker lists (keys 1 to 9), the started one
/// included.
pub const MAX_SOURCES: usize = 9;
/// The longest name a source may have, in characters.
const MAX_NAME: usize = 24;
/// How long a hidden source's notification stays on screen.
const TOAST: Duration = Duration::from_secs(8);
/// Toasts shown at once; older ones go first.
const MAX_TOASTS: usize = 3;
/// The widest a toast gets, in cells.
const TOAST_COLS: u16 = 48;
/// Characters of a notification's title and body a toast keeps.
const MAX_TEXT: usize = 200;
/// The chord's keycaps, as the picker and the Zydra menu list it.
pub const CHORD: [&str; 3] = ["alt", "\u{21E7}", "d"];

/// What a source is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Local,
    Own,
    Cloud,
}

impl Kind {
    fn of(desk: Desk) -> Self {
        match desk {
            Desk::Local => Self::Local,
            Desk::Own => Self::Own,
            Desk::Cloud => Self::Cloud,
        }
    }

    /// The picker's word for it.
    fn word(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Own => "own server",
            Self::Cloud => "cloud",
        }
    }

    /// The colour the mixed view draws this kind's borders and chips in:
    /// one fixed colour per kind, never a workspace accent, so a window's
    /// source shows by where it came from (spec 8.1, 8.4).
    pub fn color(self) -> Rgb {
        match self {
            Self::Local => Rgb { r: 0x7c, g: 0xd3, b: 0x6a },
            Self::Own => Rgb { r: 0xe8, g: 0xb3, b: 0x4b },
            Self::Cloud => Rgb { r: 0x6a, g: 0xa8, b: 0xf5 },
        }
    }
}

/// One source as configured: where it is and what the client calls it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Spec {
    pub name: String,
    pub kind: Kind,
    /// The cloud's host, or the own server's ssh destination host; empty
    /// for the local desktop.
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
}

impl Spec {
    /// The desktop the client was started with.
    pub fn started(args: &Args) -> Self {
        let kind = Kind::of(args.desk());
        let (host, user, port) = match kind {
            Kind::Local => (String::new(), None, None),
            Kind::Own | Kind::Cloud => (args.host.clone(), args.user.clone(), args.port),
        };
        let name = match kind {
            Kind::Local => "local".to_owned(),
            Kind::Cloud if host == DEFAULT_HOST => "cloud".to_owned(),
            Kind::Own | Kind::Cloud => clip_name(&host),
        };
        Self { name, kind, host, user, port }
    }

    /// The command line that opens this source: `base`'s keys, known hosts,
    /// ssh program and drawing options with this source's place.
    pub fn args(&self, base: &Args) -> Args {
        let mut args = Args { user: self.user.clone(), port: self.port, ..base.clone() };
        match self.kind {
            Kind::Local => args.target = Target::Local(DEFAULT_SESSION.into()),
            Kind::Cloud => {
                args.target = Target::Cloud;
                args.host.clone_from(&self.host);
            }
            Kind::Own => {
                args.target = Target::Ssh(Remote { session: DEFAULT_SESSION.into(), zydra: None, options: Vec::new() });
                args.host.clone_from(&self.host);
            }
        }
        // A port named here is the one to use: the base's fallback (the
        // cloud's 443, or the port the client was started with) would
        // reach another desktop.
        if let Some(port) = self.port {
            args.fallback_port = port;
        }
        args
    }

    /// The same desktop: two connections to one would push each other out.
    fn same_place(&self, other: &Self) -> bool {
        self.kind == other.kind && (self.kind == Kind::Local || (self.host.eq_ignore_ascii_case(&other.host) && self.port == other.port && self.user == other.user))
    }
}

/// What `config.toml` says about sources.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Config {
    pub sources: Vec<Spec>,
    /// One line per table skipped, for the connecting card and the log.
    pub warnings: Vec<String>,
}

/// The sources in the client's `config.toml`; none without one.
pub fn load() -> Config {
    let Some(path) = crate::settings::path() else { return Config::default() };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(_) => Config::default(),
    }
}

/// `config.toml`'s `[[source]]` tables: `name`, `kind` ("local", "own" or
/// "cloud"), `host` (`[USER@]HOST`; an own server's is required, the
/// cloud's defaults to zydra.sh, the local desktop takes none) and an
/// optional `port`. A table that cannot be used is skipped with a warning;
/// the rest still count. The file's other keys are the local desktop's
/// settings (`crate::settings`), which read it themselves.
pub fn parse(text: &str) -> Config {
    let mut config = Config::default();
    let Ok(document) = text.parse::<toml_edit::DocumentMut>() else { return config };
    let Some(item) = document.get(CONFIG_KEY) else { return config };
    let Some(tables) = item.as_array_of_tables() else {
        config.warnings.push("source: write each source as its own [[source]] table".into());
        return config;
    };
    for (index, table) in tables.iter().enumerate() {
        match source(table) {
            Ok(spec) if config.sources.iter().any(|earlier| earlier.same_place(&spec)) => {
                config.warnings.push(format!("source {}: the same desktop as an earlier one; skipped", index + 1));
            }
            Ok(_) if config.sources.len() + 1 >= MAX_SOURCES => {
                config.warnings.push(format!("source {}: at most {} sources beside the one zydra starts with; skipped", index + 1, MAX_SOURCES - 1));
            }
            Ok(spec) => config.sources.push(spec),
            Err(why) => config.warnings.push(format!("source {}: {why}; skipped", index + 1)),
        }
    }
    config
}

fn source(table: &Table) -> Result<Spec, String> {
    if let Some((key, _)) = table.iter().find(|(key, _)| !["name", "kind", "host", "port"].contains(key)) {
        return Err(format!("{key} is not a source's key (name, kind, host, port)"));
    }
    let text = |key: &str| -> Result<Option<String>, String> {
        match table.get(key) {
            None => Ok(None),
            Some(item) => item.as_str().map(|value| Some(value.trim().to_owned())).ok_or_else(|| format!("{key} is not a string")),
        }
    };
    let kind = match text("kind")?.as_deref() {
        Some("local") => Kind::Local,
        Some("own") => Kind::Own,
        Some("cloud") => Kind::Cloud,
        Some(other) => return Err(format!("kind {other:?} is not \"local\", \"own\" or \"cloud\"")),
        None => return Err("no kind (\"local\", \"own\" or \"cloud\")".into()),
    };
    let port = match table.get("port").map(Item::as_integer) {
        None => None,
        Some(Some(port @ 1..=65535)) => Some(port as u16),
        Some(_) => return Err("port is not a port number".into()),
    };
    let (user, host) = match (kind, text("host")?) {
        (Kind::Local, Some(_)) => return Err("the local desktop takes no host".into()),
        (Kind::Local, None) if port.is_some() => return Err("the local desktop takes no port".into()),
        (Kind::Local, None) if !LOCAL_BUILT => return Err("this zydra is built without the local desktop".into()),
        (Kind::Local, None) => (None, String::new()),
        (Kind::Own, None) => return Err("an own server needs its host".into()),
        (Kind::Cloud, None) => (None, DEFAULT_HOST.to_owned()),
        (Kind::Own | Kind::Cloud, Some(destination)) => user_host(&destination)?,
    };
    let name = match text("name")? {
        Some(name) if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > MAX_NAME => {
            return Err(format!("name is empty, longer than {MAX_NAME} characters or holds control characters"));
        }
        Some(name) => name,
        None => Spec { name: String::new(), kind, host: host.clone(), user: None, port: None }.default_name(),
    };
    Ok(Spec { name, kind, host, user, port })
}

impl Spec {
    fn default_name(&self) -> String {
        match self.kind {
            Kind::Local => "local".into(),
            Kind::Cloud if self.host == DEFAULT_HOST => "cloud".into(),
            Kind::Own | Kind::Cloud => clip_name(&self.host),
        }
    }
}

fn clip_name(host: &str) -> String {
    host.chars().take(MAX_NAME).collect()
}

/// `[USER@]HOST` as `zydra ssh` and `--host` take it.
fn user_host(destination: &str) -> Result<(Option<String>, String), String> {
    let (user, host) = match destination.rsplit_once('@') {
        Some((user, host)) => (Some(user.to_owned()).filter(|user| !user.is_empty()), host.to_owned()),
        None => (None, destination.to_owned()),
    };
    // A host that starts with `-` would read as an ssh option.
    if host.is_empty() || host.starts_with('-') || host.contains(char::is_whitespace) || host.chars().any(char::is_control) {
        return Err(format!("host {destination:?} is not [USER@]HOST"));
    }
    Ok((user, host))
}

/// Alt+Shift+D, the chord that shows the next source (free in the
/// desktop's default key map, `zydra_term_input::keymap`, and in the
/// front door's). Its release and repeats count too, so none reaches a
/// desktop.
pub fn is_chord(key: &Key) -> bool {
    key.mods & (mods::CTRL | mods::ALT | mods::SHIFT | mods::SUPER) == mods::ALT | mods::SHIFT && (key.code == "KeyD" || key.key.eq_ignore_ascii_case("d"))
}

/// Whether a source has its desktop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Link {
    Connecting,
    Live,
    /// Not connected, and why. A pick reconnects it.
    Dropped(String),
}

/// What the picker picked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pick {
    /// Show this source alone.
    Source(usize),
    /// Every source in one mixed view (`render::mixed`).
    All,
}

struct Entry<H> {
    spec: Spec,
    /// The app's state of a hidden source; `None` for the shown one, and
    /// for one whose connection is not made yet.
    held: Option<H>,
    link: Link,
    /// Notifications since it was last shown.
    unread: u32,
    /// The notification ids its scene held when last read; `None` until
    /// the first scene of a connection, whose notifications are history
    /// ([`Sources::first_scene`]).
    seen: Option<Vec<u64>>,
}

/// A hidden source's notification on screen.
struct Toast {
    source: usize,
    title: String,
    body: String,
    until: Instant,
}

/// The picker on screen.
struct Picker {
    selected: usize,
    placed: Option<Placed>,
}

pub struct Sources<H> {
    entries: Vec<Entry<H>>,
    shown: usize,
    /// A source picked before its connection was made: shown once it is.
    wanted: Option<usize>,
    picker: Option<Picker>,
    toasts: Vec<Toast>,
    support: NotifySupport,
    /// DEC 1004: the terminal has focus; `None` before the first report.
    focused: Option<bool>,
    /// Notifications for the terminal (OSC 99, 777 or 9), written after
    /// the next frame.
    pending: Vec<u8>,
    /// Where the next poll of the hidden sources starts, so a busy one
    /// does not keep the others waiting.
    next_poll: usize,
    /// Every source shows in the mixed view: each one's notifications are
    /// toasts, the shown one's too.
    mixed: bool,
}

impl<H> Sources<H> {
    /// `started` (shown) and the configured sources after it, those that
    /// name the started desktop left out (its name is taken from them).
    pub fn new(started: Spec, configured: Vec<Spec>, support: NotifySupport) -> Self {
        let entry = |spec: Spec| Entry { spec, held: None, link: Link::Connecting, unread: 0, seen: None };
        let mut entries = vec![entry(started)];
        for spec in configured {
            if spec.same_place(&entries[0].spec) {
                entries[0].spec.name = spec.name;
            } else if entries.len() < MAX_SOURCES {
                entries.push(entry(spec));
            }
        }
        Self { entries, shown: 0, wanted: None, picker: None, toasts: Vec::new(), support, focused: None, pending: Vec::new(), next_poll: 0, mixed: false }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn shown(&self) -> usize {
        self.shown
    }

    pub fn spec(&self, index: usize) -> &Spec {
        &self.entries[index].spec
    }

    /// The shown source became another desktop (the first-run card's
    /// local desktop).
    pub fn set_shown_spec(&mut self, spec: Spec) {
        self.entries[self.shown].spec = spec;
    }

    /// The source that names the same desktop as `spec`.
    pub fn find(&self, spec: &Spec) -> Option<usize> {
        self.entries.iter().position(|entry| entry.spec.same_place(spec))
    }

    pub fn link(&self, index: usize) -> &Link {
        &self.entries[index].link
    }

    pub fn set_link(&mut self, index: usize, link: Link) {
        self.entries[index].link = link;
    }

    pub fn held_mut(&mut self, index: usize) -> Option<&mut H> {
        self.entries.get_mut(index)?.held.as_mut()
    }

    pub fn set_held(&mut self, index: usize, held: H) {
        self.entries[index].held = Some(held);
    }

    /// Hidden source `index`'s state.
    pub fn held_ref(&self, index: usize) -> Option<&H> {
        self.entries.get(index)?.held.as_ref()
    }

    pub fn set_mixed(&mut self, mixed: bool) {
        self.mixed = mixed;
        if mixed {
            for entry in &mut self.entries {
                entry.unread = 0;
            }
            self.toasts.clear();
        }
    }

    /// Every hidden source's state, with its index.
    pub fn held(&mut self) -> impl Iterator<Item = (usize, &mut H)> {
        self.entries.iter_mut().enumerate().filter_map(|(index, entry)| Some((index, entry.held.as_mut()?)))
    }

    /// Takes every hidden source's state, at the end.
    pub fn take_all(&mut self) -> Vec<H> {
        self.entries.iter_mut().filter_map(|entry| entry.held.take()).collect()
    }

    /// The hidden sources' states in the order the next poll should try
    /// them, and moves that order on by one.
    pub fn poll_order(&mut self) -> impl Iterator<Item = (usize, &mut H)> {
        let count = self.entries.len();
        let start = self.next_poll % count.max(1);
        self.next_poll = self.next_poll.wrapping_add(1);
        let (before, after) = self.entries.split_at_mut(start);
        after.iter_mut().enumerate().map(move |(at, entry)| (start + at, entry)).chain(before.iter_mut().enumerate()).filter_map(|(index, entry)| Some((index, entry.held.as_mut()?)))
    }

    /// The source after the shown one.
    pub fn next(&self) -> usize {
        (self.shown + 1) % self.entries.len()
    }

    /// Takes hidden source `index`'s state, to show it
    /// ([`Sources::showed`]) or to replace it.
    pub fn take(&mut self, index: usize) -> Option<H> {
        if index == self.shown {
            return None;
        }
        self.entries.get_mut(index)?.held.take()
    }

    /// Source `to`, whose state [`Sources::take`] gave, shows now.
    /// `outgoing` is the state of the source shown until now, kept for it
    /// with `notifications` (the ids its scene holds now) as already shown.
    pub fn showed(&mut self, to: usize, outgoing: H, notifications: Vec<u64>) {
        let shown = &mut self.entries[self.shown];
        shown.held = Some(outgoing);
        shown.seen = Some(notifications);
        self.shown = to;
        self.wanted = None;
        self.entries[to].unread = 0;
        self.toasts.retain(|toast| toast.source != to);
    }

    /// Source `index` is wanted on screen once it can be shown.
    pub fn want(&mut self, index: usize) {
        self.wanted = Some(index);
    }

    /// Source `index` was picked before it could be shown: whether it
    /// still is, and forgets it.
    pub fn take_wanted(&mut self, index: usize) -> bool {
        if self.wanted == Some(index) {
            self.wanted = None;
            return true;
        }
        false
    }

    /// Source `index` started a connection: its first scene is history.
    pub fn new_session(&mut self, index: usize) {
        self.entries[index].seen = None;
    }

    /// Source `index`'s connection brought its first scene, which held the
    /// notifications `ids` as it came: history. Those its scene holds
    /// besides when it is read came after, so they are new, though they
    /// reached the mirror before the UI read it.
    pub fn first_scene(&mut self, index: usize, ids: Vec<u64>) {
        self.entries[index].seen = Some(ids);
    }

    /// The notifications source `index`'s scene holds now. The new ones
    /// of a hidden source, or of any source in the mixed view, count as
    /// unread, show as toasts under its name for a while and go to the
    /// terminal as notifications when it shows them. True when one was new.
    pub fn notifications(&mut self, index: usize, notifications: &[Notification], now: Instant) -> bool {
        if index == self.shown && !self.mixed {
            return false;
        }
        let ids = notifications.iter().map(|notification| notification.id).collect();
        let Some(seen) = self.entries[index].seen.replace(ids) else { return false };
        let mut any = false;
        for notification in notifications.iter().filter(|notification| !seen.contains(&notification.id)) {
            any = true;
            crate::session::log(format_args!("source {index}: notification {}", notification.id));
            let title = if notification.title.trim().is_empty() { &notification.app } else { &notification.title };
            let (title, body) = (clean(title), clean(&notification.body));
            let name = self.entries[index].spec.name.clone();
            if self.osc_wanted() {
                notify::encode(self.support, &CellText::new(&format!("{name}: {title}")), &CellText::new(&body), &mut self.pending);
            }
            self.entries[index].unread = self.entries[index].unread.saturating_add(1);
            self.toast(index, title, body, now);
        }
        any
    }

    /// A line under source `index`'s name for a while: a notification, or
    /// what went wrong with a source the user picked.
    pub fn toast(&mut self, source: usize, title: String, body: String, now: Instant) {
        self.toasts.push(Toast { source, title, body, until: now + TOAST });
        let excess = self.toasts.len().saturating_sub(MAX_TOASTS);
        self.toasts.drain(..excess);
    }

    /// As `local::notify` decides for the shown desktop's: a terminal with
    /// focus shows the toast, unless OSC 99 lets the terminal decide.
    fn osc_wanted(&self) -> bool {
        match self.support.osc {
            0 => false,
            99 if self.support.unfocused => true,
            _ => self.focused != Some(true),
        }
    }

    pub fn focus(&mut self, focused: bool) {
        self.focused = Some(focused);
    }

    /// The terminal was probed again (after a terminal session).
    pub fn configure(&mut self, support: NotifySupport) {
        self.support = support;
    }

    /// After a frame: the notifications for the terminal.
    pub fn after_present(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.pending);
    }

    /// When the next toast goes.
    pub fn deadline(&self) -> Option<Instant> {
        self.toasts.iter().map(|toast| toast.until).min()
    }

    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    pub fn open_picker(&mut self) {
        let selected = if self.mixed { self.entries.len() } else { self.shown };
        self.picker = Some(Picker { selected, placed: None });
    }

    /// The picker's rows: the sources, then All when there are several.
    fn rows(&self) -> usize {
        self.entries.len() + usize::from(self.entries.len() > 1)
    }

    /// Input while the picker is open: the source picked, if one was. The
    /// picker closes on a pick, Esc, Ctrl+C, the Zydra menu's chord or a
    /// click outside it.
    pub fn picker_input(&mut self, event: &Event) -> Option<Pick> {
        let count = self.rows();
        let sources = self.entries.len();
        let pick = |index: usize| if index < sources { Pick::Source(index) } else { Pick::All };
        let picker = self.picker.as_mut()?;
        let pick = match event {
            Event::Key(key) if key.action == KeyAction::Release => None,
            Event::Key(key) if key.key == "Escape" || is_ctrl_c(key) || crate::local::menu::is_menu_key(key) => {
                self.picker = None;
                return None;
            }
            Event::Key(key) => match key.key.as_str() {
                "ArrowUp" => {
                    picker.selected = (picker.selected + count - 1) % count;
                    None
                }
                "ArrowDown" | "Tab" => {
                    let step = if key.key == "Tab" && key.mods & mods::SHIFT != 0 { count - 1 } else { 1 };
                    picker.selected = (picker.selected + step) % count;
                    None
                }
                "Enter" => Some(pick(picker.selected)),
                _ if is_chord(key) => Some(Pick::Source((picker.selected + 1) % sources)),
                "a" | "A" if count > sources && key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 => Some(Pick::All),
                _ if key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 => {
                    let digit = key.key.chars().next().and_then(|char| char.to_digit(10)).filter(|_| key.key.chars().count() == 1);
                    digit.and_then(|digit| (digit as usize).checked_sub(1)).filter(|index| *index < sources).map(Pick::Source)
                }
                _ => None,
            },
            Event::Mouse(mouse) => {
                let placed = picker.placed.as_ref();
                let item = placed.and_then(|placed| placed.items.iter().position(|rect| contains(*rect, mouse.pos.col, mouse.pos.row)));
                let inside = placed.is_some_and(|placed| contains(placed.card, mouse.pos.col, mouse.pos.row));
                match (mouse.action, mouse.button) {
                    (PointerAction::Press, Button::Left) if item.is_some() => item.map(pick),
                    (PointerAction::Press, _) if !inside => {
                        self.picker = None;
                        return None;
                    }
                    (PointerAction::Move, _) => {
                        if let Some(item) = item {
                            picker.selected = item;
                        }
                        None
                    }
                    _ => None,
                }
            }
            Event::Text { .. } | Event::Wheel(_) | Event::Focus(_) => None,
        };
        if pick.is_some() {
            self.picker = None;
        }
        pick
    }

    /// The picker's rows: each source's name (a dot before it with unread
    /// notifications), its kind and how it is; then All, the mixed view.
    fn items(&self, selected: usize) -> Vec<side::Item> {
        let mut items: Vec<side::Item> = self.entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let dot = if entry.unread > 0 { "\u{25CF} " } else { "" };
                let state = match (&entry.link, index == self.shown && !self.mixed) {
                    (Link::Dropped(_), _) => "dropped".to_owned(),
                    (_, true) => "shown".to_owned(),
                    (Link::Connecting, false) => "connecting".to_owned(),
                    (Link::Live, false) if entry.unread > 0 => format!("{} new", entry.unread),
                    (Link::Live, false) => String::new(),
                };
                // The kind, unless the name says it already ("cloud").
                let kind = entry.spec.kind.word();
                let note = match (kind == entry.spec.name, state.is_empty()) {
                    (true, _) => state,
                    (false, true) => kind.to_owned(),
                    (false, false) => format!("{kind}, {state}"),
                };
                side::Item {
                    key: char::from_digit(index as u32 + 1, 10).unwrap_or(' '),
                    label: format!("{dot}{}", entry.spec.name),
                    note,
                    selected: index == selected,
                }
            })
            .collect();
        if self.entries.len() > 1 {
            items.push(side::Item { key: 'a', label: "All".into(), note: if self.mixed { "shown".into() } else { "every source in one view".into() }, selected: selected == self.entries.len() });
        }
        items
    }

    /// Draws the picker over the desktop (dimmed, as the Zydra menu does),
    /// or else the toasts that are still due.
    pub fn draw(&mut self, frame: &mut Frame, side: &mut Side, look: &Look, images: &mut ImageStore, now: Instant) {
        self.toasts.retain(|toast| toast.until > now);
        if let Some(selected) = self.picker.as_ref().map(|picker| picker.selected) {
            side.frozen(frame, look, images);
            let card = Card {
                title: "Sources".into(),
                aside: format!("{} next", CHORD.join(" ")),
                // Why each dropped source dropped; picking it reconnects.
                lines: self.entries.iter().filter_map(|entry| match &entry.link {
                    Link::Dropped(why) => Some((format!("{}: {}", entry.spec.name, clean(why)), side::Tone::Muted)),
                    _ => None,
                }).collect(),
                items: self.items(selected),
                hints: vec![Hint::new(&["\u{21B5}"], "show"), Hint::new(&["\u{2191}", "\u{2193}"], "move"), Hint::new(&["esc"], "close")],
                ..Card::default()
            };
            let placed = side.card(frame, look, &card, images);
            if let Some(picker) = &mut self.picker {
                picker.placed = placed;
            }
            return;
        }
        self.draw_toasts(frame, look);
    }

    /// The toasts at the top right, newest at the top: the source's name in
    /// bold, the title after it, the body under them.
    fn draw_toasts(&self, frame: &mut Frame, look: &Look) {
        let screen = frame.screen;
        let cols = TOAST_COLS.min(screen.cols.saturating_sub(2));
        if cols < 12 {
            return;
        }
        let rgb = |[r, g, b]: [u8; 3]| Rgb { r, g, b };
        let ([r, g, b], base) = (look.theme.foreground, panel_base(look.theme.canvas));
        let (fg, bg, muted) = (rgb([r, g, b]), rgb(base), rgb(over([r, g, b, 150], base)));
        let left = i32::from(screen.cols - cols - 1);
        let mut top = 1;
        for toast in self.toasts.iter().rev() {
            let height = if toast.body.is_empty() { 3 } else { 4 };
            if top + height > i32::from(screen.rows) {
                break;
            }
            frame.fill(Rect { left, top, width: cols, height: height as u16 }, &Cell::blank(fg, bg));
            let inner = cols - 4;
            let name = &self.entries[toast.source].spec.name;
            let used = text(frame, name, left + 2, top + 1, inner, fg, bg, zydra_proto::attrs::BOLD);
            text(frame, &toast.title, left + 2 + i32::from(used) + 2, top + 1, inner.saturating_sub(used + 2), fg, bg, 0);
            if !toast.body.is_empty() {
                text(frame, &toast.body, left + 2, top + 2, inner, muted, bg, 0);
            }
            top += height + 1;
        }
    }
}

/// Server text for a toast: no controls, at most [`MAX_TEXT`] characters.
fn clean(text: &str) -> String {
    text.chars().take(MAX_TEXT).map(|char| if char.is_control() { ' ' } else { char }).collect()
}

/// Text from `left` on one row, at most `width` cells; returns the cells
/// drawn. A wide grapheme that would not fit whole is left out.
#[allow(clippy::too_many_arguments)]
fn text(frame: &mut Frame, text: &str, left: i32, top: i32, width: u16, fg: Rgb, bg: Rgb, attrs: u16) -> u16 {
    let mut at: u16 = 0;
    for grapheme in text.graphemes(true) {
        let cells = match UnicodeWidthStr::width(grapheme) {
            0 => continue,
            1 => 1,
            _ => 2,
        };
        if at + cells > width {
            break;
        }
        let mut put = |col: i32, text: CellText| {
            if let Some(cell) = frame.cell_mut(col, top) {
                *cell = Cell { text, fg, bg, attrs, link: None };
            }
        };
        put(left + i32::from(at), CellText::new(grapheme));
        if cells == 2 {
            put(left + i32::from(at) + 1, CellText::default());
        }
        at += cells;
    }
    at
}

fn is_ctrl_c(key: &Key) -> bool {
    key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == mods::CTRL && (key.code == "KeyC" || key.key.eq_ignore_ascii_case("c"))
}

fn contains(area: Rect, col: u16, row: u16) -> bool {
    let (col, row) = (i32::from(col), i32::from(row));
    (area.left..area.left + i32::from(area.width)).contains(&col) && (area.top..area.top + i32::from(area.height)).contains(&row)
}

#[cfg(test)]
mod tests;
