// SPDX-License-Identifier: AGPL-3.0-only
//! Zydra's key bindings: the commands, their default chords, the user's
//! overrides and lookup. From the guest's `ui/keymap.rs`.

use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use zydra_proto::input::Key;

use crate::chord::{self, ALT_MODIFIER, CTRL_MODIFIER, ChordKey, HOST_CHORD, KeyChord, KeyEvent, SHIFT_MODIFIER, SUPER_MODIFIER};

/// A Zydra command a key binding runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Command {
    Menu,
    Launcher,
    Keys,
    Overview,
    /// The ports panel.
    Ports,
    /// The credentials panel: what the host swaps in for tools.
    Credentials,
    /// The desktop's mailbox.
    Mailbox,
    FocusLeft,
    FocusRight,
    /// The window used before, Alt+Tab-style (Cosmoja).
    CycleRecent,
    WorkspaceUp,
    WorkspaceDown,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    Fullscreen,
    LeaveFullscreen,
    EvenPair,
    RenameWorkspace,
    CloseWindow,
    KillWindow,
    Restart,
    StackMode,
    CancelMaintenance,
    TimelinePin,
    TimelinePause,
    TimelineBack,
    TimelineForward,
    TimelineTree,
    /// Tiling or Cosmoja, the floating layout.
    Layout,
    /// The prompt box on the focused window: ask the agent about it.
    Ask,
    /// The side chat with the agent, docked on the left.
    SideChat,
    /// Pins the side chat (the windows make room) or lets it float over
    /// them again; opens it pinned.
    PinSideChat,
}

/// The group a command is listed under.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Area {
    Panels,
    Windows,
    Workspaces,
    Modes,
    Timeline,
}

impl Area {
    pub fn label(self) -> &'static str {
        match self {
            Self::Panels => "Panels",
            Self::Windows => "Windows",
            Self::Workspaces => "Workspaces",
            Self::Modes => "Modes",
            Self::Timeline => "Timeline",
        }
    }
}

const fn alt(key: ChordKey) -> KeyChord {
    KeyChord::new(key, ALT_MODIFIER)
}

const fn alt_shift(key: ChordKey) -> KeyChord {
    KeyChord::new(key, ALT_MODIFIER | SHIFT_MODIFIER)
}

impl Command {
    /// Every command, in the order the key list shows them (grouped by area).
    pub const ALL: [Command; 34] = [
        Self::Menu,
        Self::Launcher,
        Self::Keys,
        Self::Overview,
        Self::Ask,
        Self::SideChat,
        Self::PinSideChat,
        Self::Ports,
        Self::Credentials,
        Self::Mailbox,
        Self::FocusLeft,
        Self::FocusRight,
        Self::CycleRecent,
        Self::MoveLeft,
        Self::MoveRight,
        Self::Fullscreen,
        Self::LeaveFullscreen,
        Self::EvenPair,
        Self::CloseWindow,
        Self::KillWindow,
        Self::Restart,
        Self::WorkspaceUp,
        Self::WorkspaceDown,
        Self::MoveUp,
        Self::MoveDown,
        Self::RenameWorkspace,
        Self::StackMode,
        Self::CancelMaintenance,
        Self::Layout,
        Self::TimelinePin,
        Self::TimelinePause,
        Self::TimelineBack,
        Self::TimelineForward,
        Self::TimelineTree,
    ];

    /// The stable name saved with overrides, e.g. "focus-left".
    pub fn name(self) -> &'static str {
        match self {
            Self::Menu => "menu",
            Self::Launcher => "launcher",
            Self::Keys => "keys",
            Self::Overview => "overview",
            Self::Ports => "ports",
            Self::Credentials => "credentials",
            Self::Mailbox => "mailbox",
            Self::FocusLeft => "focus-left",
            Self::FocusRight => "focus-right",
            Self::CycleRecent => "cycle-recent",
            Self::WorkspaceUp => "workspace-up",
            Self::WorkspaceDown => "workspace-down",
            Self::MoveLeft => "move-left",
            Self::MoveRight => "move-right",
            Self::MoveUp => "move-up",
            Self::MoveDown => "move-down",
            Self::Fullscreen => "fullscreen",
            Self::LeaveFullscreen => "leave-fullscreen",
            Self::EvenPair => "even-pair",
            Self::RenameWorkspace => "rename-workspace",
            Self::CloseWindow => "close-window",
            Self::KillWindow => "kill-window",
            Self::Restart => "restart",
            Self::StackMode => "stack-mode",
            Self::CancelMaintenance => "cancel-maintenance",
            Self::TimelinePin => "timeline-pin",
            Self::TimelinePause => "timeline-pause",
            Self::TimelineBack => "timeline-back",
            Self::TimelineForward => "timeline-forward",
            Self::TimelineTree => "timeline-tree",
            Self::Layout => "layout",
            Self::Ask => "ask",
            Self::SideChat => "side-chat",
            Self::PinSideChat => "pin-side-chat",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.name() == name)
    }

    /// What the key list shows, e.g. "Focus the window to the left".
    pub fn label(self) -> &'static str {
        match self {
            Self::Menu => "Open the menu",
            Self::Launcher => "Open the launcher",
            Self::Keys => "Show key bindings",
            Self::Overview => "Overview of all workspaces",
            Self::Ports => "Publish ports",
            Self::Credentials => "Credentials for tools",
            Self::Mailbox => "Mailbox",
            Self::FocusLeft => "Focus the window to the left",
            Self::FocusRight => "Focus the window to the right",
            Self::CycleRecent => "Switch to the window used before",
            Self::MoveLeft => "Move the window left",
            Self::MoveRight => "Move the window right",
            Self::Fullscreen => "Fullscreen on or off",
            Self::LeaveFullscreen => "Leave fullscreen",
            Self::EvenPair => "Even out the focused pair",
            Self::CloseWindow => "Close the window",
            Self::KillWindow => "Kill the app",
            Self::Restart => "Restart a stopped app",
            Self::WorkspaceUp => "Go to the workspace above",
            Self::WorkspaceDown => "Go to the workspace below",
            Self::MoveUp => "Move the window up a workspace",
            Self::MoveDown => "Move the window down a workspace",
            Self::RenameWorkspace => "Rename the workspace",
            Self::StackMode => "Stack mode (hold)",
            Self::CancelMaintenance => "Cancel the running update",
            Self::TimelinePin => "Pin this moment on the timeline",
            Self::TimelinePause => "Pause or resume recording",
            Self::TimelineBack => "Watch back: the previous marker",
            Self::TimelineForward => "Watch on: the next marker, or live",
            Self::TimelineTree => "Show the timeline's branches",
            Self::Layout => "Tiling or Cosmoja layout",
            Self::Ask => "Ask the agent about the window",
            Self::SideChat => "Side chat with the agent",
            Self::PinSideChat => "Pin the side chat, or float it",
        }
    }

    pub fn area(self) -> Area {
        match self {
            Self::Menu | Self::Launcher | Self::Keys | Self::Overview | Self::Ask | Self::SideChat | Self::PinSideChat | Self::Ports | Self::Credentials | Self::Mailbox => Area::Panels,
            Self::FocusLeft
            | Self::FocusRight
            | Self::CycleRecent
            | Self::MoveLeft
            | Self::MoveRight
            | Self::Fullscreen
            | Self::LeaveFullscreen
            | Self::EvenPair
            | Self::CloseWindow
            | Self::KillWindow
            | Self::Restart => Area::Windows,
            Self::WorkspaceUp | Self::WorkspaceDown | Self::MoveUp | Self::MoveDown | Self::RenameWorkspace => Area::Workspaces,
            Self::StackMode | Self::CancelMaintenance | Self::Layout => Area::Modes,
            Self::TimelinePin | Self::TimelinePause | Self::TimelineBack | Self::TimelineForward | Self::TimelineTree => Area::Timeline,
        }
    }

    pub fn defaults(self) -> Vec<KeyChord> {
        use ChordKey::*;
        match self {
            // Alt+Shift+Q stays: a Mac terminal whose Option types characters
            // sends Option+M as µ, which people type, but Option+Shift+Q as Œ.
            Self::Menu => vec![alt(Char('m')), alt_shift(Char('q'))],
            Self::Launcher => vec![alt(Char('p')), alt_shift(Char('p'))],
            Self::Keys => vec![alt(Char('/'))],
            Self::Overview => vec![alt(Char(' ')), alt(Char('o'))],
            // The owner's choice (publish spec 1.3).
            Self::Ports => vec![alt(Char('i'))],
            // No key by default: every free Alt letter is some shell tool's
            // (Alt+C is fzf's cd widget). Settings opens the host's dialog;
            // users may bind one for this list.
            Self::Credentials => Vec::new(),
            // No key by default either: the status bar's item, the dock,
            // the menu and the launcher open it; users may bind one.
            Self::Mailbox => Vec::new(),
            Self::FocusLeft => vec![alt(Char('h')), alt(Left)],
            Self::FocusRight => vec![alt(Char('l')), alt(Right)],
            // Alt+Tab as on other desktops, where the computer's own window
            // manager leaves it; Alt+` where it does not.
            Self::CycleRecent => vec![alt(Tab), alt(Char('`'))],
            Self::WorkspaceUp => vec![alt(Char('k')), alt(Up)],
            Self::WorkspaceDown => vec![alt(Char('j')), alt(Down)],
            Self::MoveLeft => vec![alt_shift(Char('h')), alt_shift(Left)],
            Self::MoveRight => vec![alt_shift(Char('l')), alt_shift(Right)],
            Self::MoveUp => vec![alt_shift(Char('k')), alt_shift(Up)],
            Self::MoveDown => vec![alt_shift(Char('j')), alt_shift(Down)],
            Self::Fullscreen => vec![alt(Char('f'))],
            Self::LeaveFullscreen => vec![alt(Escape)],
            Self::EvenPair => vec![alt(Char('n'))],
            Self::RenameWorkspace => vec![alt(Char('e'))],
            Self::CloseWindow => vec![alt(Char('w'))],
            Self::KillWindow => vec![alt(Char('q'))],
            Self::Restart => vec![alt_shift(Char('r'))],
            Self::StackMode => vec![alt(Char('s'))],
            Self::CancelMaintenance => vec![alt(Char('g'))],
            // Beside the menu's Alt+M.
            Self::TimelinePin => vec![alt_shift(Char('m'))],
            Self::TimelinePause => vec![alt_shift(Char('t'))],
            // Alt+. only acts while watching; live, it stays the shell's
            // insert-last-argument key.
            Self::TimelineBack => vec![alt(Char(','))],
            Self::TimelineForward => vec![alt(Char('.'))],
            Self::TimelineTree => vec![alt(Char('t'))],
            // C for Cosmoja; a plain Alt letter would take a shell's key.
            Self::Layout => vec![alt_shift(Char('c'))],
            // Free in the guest and the local desktop; on a Mac terminal whose
            // Option types characters they arrive as Å and Í (open question 6
            // of the ZPKM v2 spec).
            Self::Ask => vec![alt_shift(Char('a'))],
            Self::SideChat => vec![alt_shift(Char('s'))],
            // F for float: Alt+Shift+D is the native client's next source.
            Self::PinSideChat => vec![alt_shift(Char('f'))],
        }
    }

    /// Commands that must keep at least one key: Menu and Keys.
    pub fn required(self) -> bool {
        matches!(self, Self::Menu | Self::Keys)
    }

    /// Commands a held key repeats: moves. Toggles (panels, fullscreen) and
    /// one-shot actions (close, kill, rename) act on the press alone, so a
    /// held key does not flicker a panel or close several windows.
    pub fn repeats(self) -> bool {
        matches!(
            self,
            Self::FocusLeft
                | Self::FocusRight
                | Self::WorkspaceUp
                | Self::WorkspaceDown
                | Self::MoveLeft
                | Self::MoveRight
                | Self::MoveUp
                | Self::MoveDown
                | Self::TimelineBack
                | Self::TimelineForward
        )
    }
}

/// What one key event of a bound chord does (the guest's `run_binding`).
/// Every event of a bound chord is the desktop's: none reaches the program.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fired {
    /// A press, or a repeat of a command that repeats: run it.
    Run(Command),
    /// A repeat of a toggle or one-shot command: nothing happens.
    Held(Command),
    /// The release that follows the press: nothing happens.
    Released(Command),
}

/// The chords bound to each command. No chord is bound to two commands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Keymap {
    bindings: BTreeMap<Command, Vec<KeyChord>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self { bindings: Command::ALL.into_iter().map(|command| (command, command.defaults())).collect() }
    }
}

impl Keymap {
    /// Applies saved overrides (command name to chord texts) on top of the
    /// defaults. Unknown names, unparsable or unbindable chords are skipped.
    /// A saved chord wins over any command's default, so a new command's
    /// default key never takes one the user bound before it came. A chord
    /// saved for several commands stays with the first command in
    /// `Command::ALL` order and is dropped from the others; a required
    /// command left without keys gets its defaults back (without chords
    /// already used elsewhere).
    pub fn from_overrides(overrides: &BTreeMap<String, Vec<String>>) -> Self {
        let mut saved: BTreeMap<Command, Vec<KeyChord>> = BTreeMap::new();
        for (name, texts) in overrides {
            let Some(command) = Command::from_name(name) else {
                continue;
            };
            saved.insert(command, texts.iter().filter_map(|text| chord::parse(text)).filter(|&chord| bindable(chord)).collect());
        }
        let (own, default): (Vec<Command>, Vec<Command>) = Command::ALL.into_iter().partition(|command| saved.contains_key(command));
        let mut keymap = Self { bindings: BTreeMap::new() };
        for command in own.into_iter().chain(default) {
            let mut chords = Vec::new();
            for chord in saved.remove(&command).unwrap_or_else(|| command.defaults()) {
                if !chords.contains(&chord) && keymap.command(chord).is_none() {
                    chords.push(chord);
                }
            }
            keymap.bindings.insert(command, chords);
        }
        keymap.refill_required();
        keymap
    }

    /// The overrides to save: only commands whose chords differ from their
    /// defaults (an unbound command saves an empty list).
    pub fn overrides(&self) -> BTreeMap<String, Vec<String>> {
        Command::ALL
            .into_iter()
            .filter(|&command| !self.is_default(command))
            .map(|command| (command.name().to_owned(), self.chords(command).iter().map(KeyChord::text).collect()))
            .collect()
    }

    pub fn command(&self, chord: KeyChord) -> Option<Command> {
        self.bindings.iter().find(|(_, chords)| chords.contains(&chord)).map(|(command, _)| *command)
    }

    pub fn chords(&self, command: Command) -> &[KeyChord] {
        self.bindings.get(&command).map_or(&[], Vec::as_slice)
    }

    /// What a key event of `chord` does; `None` when no command holds the
    /// chord, so the key goes to the program. A desktop chord runs on press
    /// and, for a command that repeats, on repeat; never on release.
    pub fn fire(&self, chord: KeyChord, event: KeyEvent) -> Option<Fired> {
        let command = self.command(chord)?;
        Some(match event {
            KeyEvent::Release => Fired::Released(command),
            KeyEvent::Repeat if !command.repeats() => Fired::Held(command),
            KeyEvent::Press | KeyEvent::Repeat => Fired::Run(command),
        })
    }

    /// [`Self::fire`] for a protocol key (`chord::of_key` and its action).
    pub fn fire_key(&self, key: &Key) -> Option<Fired> {
        self.fire(chord::of_key(key)?, key.action.into())
    }

    /// The other command `chord` is bound to, if any.
    pub fn conflict(&self, command: Command, chord: KeyChord) -> Option<Command> {
        self.command(chord).filter(|&holder| holder != command)
    }

    /// Replaces the command's chords with `chord`, taking it from any other
    /// command. Returns the command it was taken from. A required command
    /// left without keys gets back its defaults that no other command holds.
    pub fn replace(&mut self, command: Command, chord: KeyChord) -> Option<Command> {
        let taken = self.take(command, chord);
        self.bindings.insert(command, vec![chord]);
        self.refill_required();
        taken
    }

    /// Adds `chord` to the command (no duplicate), taking it from any other
    /// command. Returns the command it was taken from. A required command
    /// left without keys gets back its defaults that no other command holds.
    pub fn add(&mut self, command: Command, chord: KeyChord) -> Option<Command> {
        let taken = self.take(command, chord);
        let chords = self.bindings.entry(command).or_default();
        if !chords.contains(&chord) {
            chords.push(chord);
        }
        self.refill_required();
        taken
    }

    /// Removes every chord of the command; returns false (and changes
    /// nothing) for a required command.
    pub fn clear(&mut self, command: Command) -> bool {
        if command.required() {
            return false;
        }
        self.bindings.insert(command, Vec::new());
        true
    }

    /// Restores the command's defaults, taking each default chord from
    /// whichever command holds it, except the last key of a required
    /// command, which stays. Returns whether every default came back. A
    /// required command that would be left without keys keeps the ones it
    /// has.
    pub fn reset(&mut self, command: Command) -> bool {
        let mut restored = Vec::new();
        let mut complete = true;
        for chord in command.defaults() {
            match self.conflict(command, chord) {
                Some(holder) if holder.required() && self.chords(holder).len() == 1 => {
                    complete = false;
                }
                _ => {
                    self.take(command, chord);
                    restored.push(chord);
                }
            }
        }
        if restored.is_empty() && command.required() {
            return false;
        }
        self.bindings.insert(command, restored);
        self.refill_required();
        complete
    }

    pub fn reset_all(&mut self) {
        *self = Self::default();
    }

    pub fn is_default(&self, command: Command) -> bool {
        self.chords(command) == command.defaults()
    }

    /// Removes `chord` from any command other than `command`; returns that command.
    fn take(&mut self, command: Command, chord: KeyChord) -> Option<Command> {
        let holder = self.conflict(command, chord)?;
        if let Some(chords) = self.bindings.get_mut(&holder) {
            chords.retain(|&bound| bound != chord);
        }
        Some(holder)
    }

    fn refill_required(&mut self) {
        for command in Command::ALL {
            if command.required() && self.chords(command).is_empty() {
                let free = command.defaults().into_iter().filter(|&chord| self.command(chord).is_none()).collect();
                self.bindings.insert(command, free);
            }
        }
    }
}

/// Whether a chord may be bound: it holds Alt, Ctrl or Super. Plain and
/// Shift-only keys would steal typing. The client's `HOST_CHORD` never
/// reaches the desktop.
pub fn bindable(chord: KeyChord) -> bool {
    chord.modifiers & (ALT_MODIFIER | CTRL_MODIFIER | SUPER_MODIFIER) != 0 && chord != HOST_CHORD
}

/// The keycaps a chord shows, modifiers first (alt, ctrl, super, then ⇧ for
/// shift), then the key. Alt+Shift+q shows ["alt", "⇧", "q"].
pub fn keycaps(chord: KeyChord) -> Vec<String> {
    let mut caps: Vec<String> = [(ALT_MODIFIER, "alt"), (CTRL_MODIFIER, "ctrl"), (SUPER_MODIFIER, "super"), (SHIFT_MODIFIER, "\u{21E7}")]
        .into_iter()
        .filter(|&(bit, _)| chord.modifiers & bit != 0)
        .map(|(_, cap)| cap.to_owned())
        .collect();
    caps.push(match chord.key {
        ChordKey::Char(' ') => "space".to_owned(),
        ChordKey::Char(character) => character.to_string(),
        ChordKey::Left => "\u{2190}".to_owned(),
        ChordKey::Right => "\u{2192}".to_owned(),
        ChordKey::Up => "\u{2191}".to_owned(),
        ChordKey::Down => "\u{2193}".to_owned(),
        ChordKey::Escape => "esc".to_owned(),
        ChordKey::Enter => "\u{21B5}".to_owned(),
        ChordKey::Tab => "tab".to_owned(),
        ChordKey::Backspace => "\u{232B}".to_owned(),
    });
    caps
}
