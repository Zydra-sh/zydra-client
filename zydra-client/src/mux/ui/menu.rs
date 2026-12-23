// SPDX-License-Identifier: AGPL-3.0-only
//! Alt+M: the local menu as a `PanelModel` in the guest's styles
//! (`backend/src/ui/menu.rs`): Main (Settings, Keys, Cloud desktop, Detach,
//! Quit Zydra), Settings (the "Desktop look" rows that apply locally,
//! "Reopen my commands after a restart", "GUI apps in tiles (preview)" and
//! "Daily usage report"),
//! Keys (the command list with its chords, edited as the guest's key
//! binding list, `backend/src/ui/bindings.rs`) and Cloud desktop (the upsell's four rows), and the launcher's cards
//! (Web browser, Code, GUI apps). Every key is answered in the server.
//!
//! Keys: Up and Down (and Tab) move, Enter or a row's letter picks, Esc
//! goes back a page and closes on Main. A click picks its row
//! ([`Menu::action`]); hover moves the selection ([`Menu::select`]).
//!
//! On the Keys page Enter captures a new chord for the selected command,
//! `a` adds one, Backspace removes them, `r` restores the command's
//! defaults and `R` every command's. A chord another command holds asks
//! before it moves (Enter moves it, Esc keeps it). Chords must hold Alt,
//! Ctrl or Super. Every change comes back as [`Action::Rebind`], so the
//! server saves `config.toml` and rebuilds its keys.
//!
//! Nothing here writes a file: a change to the settings comes back as
//! [`Outcome::Changed`] (or an [`Action`]) and the server saves them on its
//! saver thread. An `fsync` here, on the server's event loop, froze the
//! desktop for seconds under heavy disk load.

use zydra_layout::cosmoja::LayoutMode;
use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, mods};
use zydra_proto::scene::{Check, ModelEntry, PanelKind, PanelModel, Symbol, Tone};
use zydra_term_input::chord::{self, HOST_CHORD, KeyChord};
use zydra_term_input::keymap::{Area, Command, Keymap, bindable, keycaps};

use super::browser::{self, Install};
use super::list::{self, Hint, ListPage};
use super::{MENU_PANEL, Surface, View};
use crate::settings::{Settings, Start};

/// The menu's pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// Settings, Keys, Cloud desktop, Detach, Quit Zydra.
    Main,
    /// The guest's "Desktop look" rows that apply locally, and "Reopen my
    /// commands after a restart".
    Settings,
    /// The command list with labels and chords, and its editor.
    Keys,
    /// The cloud upsell's four rows.
    Cloud,
    /// The launcher's Web browser with no browser on this computer: a card
    /// that says how to add one, a row per install command.
    Browser,
    /// GUI apps in tiles, a preview: a card that says what they are, the
    /// switch that turns them on, and how to install Xvfb when it is missing.
    Gui,
}

/// What a key or click on a menu or the launcher did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Redraw,
    /// A setting changed: the server redraws and saves the settings.
    Changed,
    Closed,
    Act(Action),
}

/// What the server does for a menu or launcher choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Detach,
    Quit,
    /// Settings' Layout row: the server switches the desktop and saves the
    /// settings with it.
    SetLayout(LayoutMode),
    /// The Keys page changed `Settings.keys`: the command's name (empty
    /// when every command went back to its defaults) and its chords' texts
    /// now. The server saves the settings and rebuilds its keys from
    /// `Settings.keys`, which may have moved a chord from another command
    /// too. The page stays open ([`Action::closes_panel`]).
    Rebind(String, Vec<String>),
    OpenTerminal,
    /// A command line from the launcher, run as `$SHELL -c 'exec CMD'`.
    Run(String),
    /// A GUI app from the launcher's Apps rows, its name and command
    /// (POSIX shell): it opens in a tile by capture (`mux/capture`).
    OpenApp(String, String),
    /// The launcher's "Capture a window": a window already on the user's
    /// Wayland desktop, picked in the desktop's own dialog.
    CaptureWindow,
    /// Settings' "Agent": the side chat with its agent settings (ZPKM
    /// spec 5: model, memory, notes, tools).
    AgentSettings,
    /// Open the Cloud desktop page, naming a cloud recipe when one was picked.
    OpenCloud(Option<String>),
    /// Open this address in the user's browser (`xdg-open`, `open`); the
    /// Cloud page's rows.
    OpenUrl(String),
    /// The launcher's Web browser found none: the server opens the card
    /// that says how to add one ([`Menu::browser_help`]).
    BrowserHelp,
    /// Code found no terminal-code: the server opens the card that says how
    /// to add it ([`Menu::code_help`]).
    CodeHelp,
    /// The launcher's "GUI apps (preview)": the server opens the card that
    /// says what GUI apps in tiles are and turns them on
    /// ([`Menu::gui_help`]).
    GuiHelp,
    /// A new terminal with this command typed at its prompt, not run: the
    /// card's install rows, so the user sees and starts what runs.
    Prefill(String),
    /// Alt+Q's question answered Kill: window `handle`'s app ends at once
    /// ([`super::KillDialog`]).
    Kill(u32),
}

impl Action {
    /// Whether the menu or launcher closes when it asks for this: every
    /// action but a Keys page change, after which the page stays.
    pub fn closes_panel(&self) -> bool {
        !matches!(self, Self::Rebind(..))
    }
}

/// The Cloud page's rows: (words, the zydra.sh page they open).
pub const CLOUD_ROWS: [(&str, &str); 4] = [
    ("Try a cloud desktop", "https://zydra.sh/"),
    ("Free for 3 days (GitHub)", "https://zydra.sh/github"),
    ("$5 for your first week", "https://zydra.sh/pricing"),
    ("Plans: $20, $40", "https://zydra.sh/pricing"),
];
const CLOUD_NOTES: [&str; 4] = ["15 minutes, no sign-up", "", "", ""];
/// What the Cloud page says to copy, for a terminal without a browser.
pub const CLOUD_SSH: &str = "or run: ssh zydra.sh";

// Action numbers: Main's rows from 1, Settings' from 20, Cloud's from 40,
// Keys' from 100 (one per command, by its place in `Command::ALL`).
const SETTINGS: u32 = 1;
const KEYS: u32 = 2;
const CLOUD: u32 = 3;
const DETACH: u32 = 4;
const QUIT: u32 = 5;
const LAYOUT: u32 = 20;
const TRANSPARENCY: u32 = 21;
const FROSTED: u32 = 22;
const REDUCED_MOTION: u32 = 23;
const RESUME: u32 = 24;
const WALLPAPER: u32 = 25;
const GUI_APPS: u32 = 26;
const RESTORE: u32 = 27;
const SCROLLBACK: u32 = 28;
const BOXY: u32 = 29;
const AGENT: u32 = 30;
const HOT_CORNER: u32 = 31;
const SIDE_OVERLAY: u32 = 32;
const ZYDRA_COLORS: u32 = 33;
const START: u32 = 34;
const TELEMETRY: u32 = 35;
const CLOUD_FIRST: u32 = 40;
const INSTALL_FIRST: u32 = 60;
const EDITOR_FIRST: u32 = 80;
const KEYS_FIRST: u32 = 100;

/// The areas in the guest's list order (`bindings.rs`'s `AREAS`).
const AREAS: [Area; 5] = [Area::Panels, Area::Windows, Area::Workspaces, Area::Modes, Area::Timeline];
/// The Keys page's hints while it waits for a chord, and while it asks
/// about one another command holds.
const CAPTURE_HINTS: [Hint<'static>; 1] = [(&["esc"], "cancel")];
const CONFLICT_HINTS: [Hint<'static>; 2] = [(&["\u{21B5}"], "move it here"), (&["esc"], "keep it")];

/// The Keys page's editor (the guest's `bindings::Editing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Editing {
    Browse,
    /// Waiting for a chord; `add` keeps the command's other keys.
    Capture { command: Command, add: bool },
    /// The captured chord belongs to `other`; Enter moves it here.
    Conflict { command: Command, chord: KeyChord, other: Command, add: bool },
}

/// The page stack and each page's selection.
#[derive(Clone, Debug)]
pub struct Menu {
    pages: Vec<(Page, u32)>,
    /// The recipe the Cloud page names.
    recipe: Option<String>,
    editing: Editing,
    /// The Keys page's last word ("alt+y saved."), in its tone.
    message: Option<(String, Tone)>,
    /// The browser card's install rows, found when it opened.
    installs: Vec<Install>,
    /// The Code card's editors, and whether the card is Code's.
    editors: Vec<String>,
    code: bool,
}

impl Menu {
    /// The menu on `page`. A page other than Main opens over Main, so
    /// Escape goes back to it (the bar's Keys and Cloud items).
    pub fn open(page: Page) -> Self {
        let mut menu = Self { pages: Vec::new(), recipe: None, editing: Editing::Browse, message: None, installs: Vec::new(), editors: Vec::new(), code: false };
        menu.push(Page::Main);
        if page != Page::Main {
            menu.push(page);
        }
        menu
    }

    /// The Cloud page naming a cloud recipe picked in the launcher.
    pub fn cloud(recipe: Option<String>) -> Self {
        let mut menu = Self::open(Page::Cloud);
        menu.recipe = recipe;
        menu
    }

    /// The browser card on its own: Escape closes it.
    pub fn browser_help() -> Self {
        let mut menu = Self { pages: Vec::new(), recipe: None, editing: Editing::Browse, message: None, installs: browser::installs(), editors: Vec::new(), code: false };
        menu.push(Page::Browser);
        menu
    }

    /// The Code card on its own: terminal-code's install first, then the
    /// editors installed here.
    pub fn code_help() -> Self {
        let mut menu = Self { pages: Vec::new(), recipe: None, editing: Editing::Browse, message: None, installs: browser::code_installs(), editors: browser::editors(), code: true };
        menu.push(Page::Browser);
        menu
    }

    /// The GUI apps card on its own: its switch, then how to install Xvfb
    /// when it is not here.
    pub fn gui_help() -> Self {
        let installs = if crate::mux::capture::find_xvfb().is_some() { Vec::new() } else { super::apps::xvfb_installs() };
        let mut menu = Self { pages: Vec::new(), recipe: None, editing: Editing::Browse, message: None, installs, editors: Vec::new(), code: false };
        menu.push(Page::Gui);
        menu
    }

    pub fn page(&self) -> Page {
        self.pages.last().map_or(Page::Main, |(page, _)| *page)
    }

    fn push(&mut self, page: Page) {
        let first = actions(&entries(page, &Settings::default(), None, Editing::Browse, &self.installs, &self.editors)).first().copied().unwrap_or(0);
        self.pages.push((page, first));
    }

    fn selected(&self) -> u32 {
        self.pages.last().map_or(0, |(_, selected)| *selected)
    }

    fn entries(&self, settings: &Settings) -> Vec<ModelEntry> {
        entries(self.page(), settings, self.recipe.as_deref(), self.editing, &self.installs, &self.editors)
    }

    pub fn key(&mut self, key: &Key, view: &View, settings: &mut Settings) -> Outcome {
        let _ = view;
        if key.action == KeyAction::Release {
            return Outcome::Ignored;
        }
        if self.page() == Page::Keys && self.editing != Editing::Browse {
            return self.edit_key(key, settings);
        }
        if key.mods & (mods::CTRL | mods::ALT | mods::SUPER) != 0 && key.key != "Escape" {
            return if key.mods & mods::CTRL != 0 && key.key.eq_ignore_ascii_case("c") { Outcome::Closed } else { Outcome::Ignored };
        }
        if self.page() == Page::Keys
            && let Some(outcome) = self.keys_key(key, settings)
        {
            return outcome;
        }
        let entries = self.entries(settings);
        let actions = actions(&entries);
        let at = actions.iter().position(|action| *action == self.selected());
        let step = |by: isize| {
            let count = actions.len() as isize;
            let from = at.map_or(if by > 0 { -1 } else { 0 }, |at| at as isize);
            actions.get((from + by).rem_euclid(count.max(1)) as usize).copied()
        };
        // The Keys page moves with j and k too, as the guest's list.
        let name = match (self.page(), key.key.as_str()) {
            (Page::Keys, "k") => "ArrowUp",
            (Page::Keys, "j") => "ArrowDown",
            (_, name) => name,
        };
        let moved = match name {
            "ArrowUp" => step(-1),
            "ArrowDown" => step(1),
            "Tab" if key.mods & mods::SHIFT != 0 => step(-1),
            "Tab" => step(1),
            "Home" => actions.first().copied(),
            "End" => actions.last().copied(),
            "Escape" | "Backspace" | "ArrowLeft" => return self.back(),
            "Enter" | " " | "ArrowRight" => return self.pick(self.selected(), settings),
            // The Keys page's letters are its editor's (`keys_key`); a
            // row's chord chips are not its letter.
            _ if self.page() == Page::Keys => None,
            letter => {
                let mut chars = letter.chars();
                return match (chars.next(), chars.next()) {
                    (Some(char), None) => match entries.iter().find(|entry| entry.enabled && entry.shortcut.last().is_some_and(|key| key.chars().eq([char.to_ascii_lowercase()]))) {
                        Some(entry) => self.pick(entry.action, settings),
                        None => Outcome::Ignored,
                    },
                    _ => Outcome::Ignored,
                };
            }
        };
        match moved {
            Some(action) => {
                self.set_selected(action);
                if self.page() == Page::Keys {
                    self.message = None;
                }
                Outcome::Redraw
            }
            None => Outcome::Ignored,
        }
    }

    /// Back a page; closed past Main.
    fn back(&mut self) -> Outcome {
        self.pages.pop();
        self.editing = Editing::Browse;
        self.message = None;
        if self.pages.is_empty() { Outcome::Closed } else { Outcome::Redraw }
    }

    /// The Keys page's own keys while browsing; None for the list's
    /// movement and Esc, which every page shares.
    fn keys_key(&mut self, key: &Key, settings: &mut Settings) -> Option<Outcome> {
        let command = command_of(self.selected())?;
        Some(match key.key.as_str() {
            "Enter" | " " | "ArrowRight" => self.capture(command, false),
            "a" => self.capture(command, true),
            "Backspace" | "Delete" | "x" => {
                let mut keymap = Keymap::from_overrides(&settings.keys);
                if keymap.clear(command) {
                    self.message = Some((format!("\u{201C}{}\u{201D} has no key now.", crate::mux::keymap::label(command)), Tone::PLAIN));
                    self.save_keys(command.name(), &keymap, settings)
                } else {
                    self.message = Some((format!("\u{201C}{}\u{201D} needs a key.", crate::mux::keymap::label(command)), Tone::DANGER));
                    Outcome::Redraw
                }
            }
            "r" => {
                let mut keymap = Keymap::from_overrides(&settings.keys);
                let message = if keymap.reset(command) {
                    format!("\u{201C}{}\u{201D} has its default keys.", crate::mux::keymap::label(command))
                } else {
                    format!("Some default keys of \u{201C}{}\u{201D} stay with a command that needs them.", crate::mux::keymap::label(command))
                };
                self.message = Some((message, Tone::PLAIN));
                self.save_keys(command.name(), &keymap, settings)
            }
            "R" => {
                let mut keymap = Keymap::from_overrides(&settings.keys);
                keymap.reset_all();
                self.message = Some(("Every binding has its default keys.".into(), Tone::PLAIN));
                self.save_keys("", &keymap, settings)
            }
            "q" => self.back(),
            _ => return None,
        })
    }

    fn capture(&mut self, command: Command, add: bool) -> Outcome {
        self.editing = Editing::Capture { command, add };
        self.message = None;
        Outcome::Redraw
    }

    /// A key while the Keys page waits for a chord or asks about a
    /// conflict (the guest's `consume_bindings`).
    fn edit_key(&mut self, key: &Key, settings: &mut Settings) -> Outcome {
        let plain = key.mods & (mods::CTRL | mods::ALT | mods::SUPER | mods::SHIFT) == 0;
        match self.editing {
            Editing::Browse => Outcome::Ignored,
            Editing::Capture { command, add } => {
                if plain && key.key == "Escape" {
                    self.editing = Editing::Browse;
                    self.message = None;
                    return Outcome::Redraw;
                }
                if key.action != KeyAction::Press {
                    // A held key's repeats are not a new chord.
                    return Outcome::Redraw;
                }
                // Modifiers alone and keys with no chord wait for the rest.
                let Some(chord) = chord::of_key(key) else { return Outcome::Redraw };
                if chord == HOST_CHORD {
                    self.message = Some(("Alt+Shift+Z is Zydra's own key for the host menu.".into(), Tone::DANGER));
                    return Outcome::Redraw;
                }
                if !bindable(chord) {
                    self.message = Some(("Hold Alt, Ctrl or Super with the key.".into(), Tone::DANGER));
                    return Outcome::Redraw;
                }
                match Keymap::from_overrides(&settings.keys).conflict(command, chord) {
                    Some(other) => {
                        self.editing = Editing::Conflict { command, chord, other, add };
                        self.message = None;
                        Outcome::Redraw
                    }
                    None => self.bind(command, chord, add, settings),
                }
            }
            Editing::Conflict { command, chord, other, add } => match key.key.as_str() {
                "Enter" | "y" if plain => {
                    let keymap = Keymap::from_overrides(&settings.keys);
                    if other.required() && keymap.chords(other).len() == 1 {
                        self.editing = Editing::Browse;
                        self.message = Some((format!("\u{201C}{}\u{201D} needs a key; give it another one first.", crate::mux::keymap::label(other)), Tone::DANGER));
                        Outcome::Redraw
                    } else {
                        self.bind(command, chord, add, settings)
                    }
                }
                "Escape" | "n" if plain => {
                    self.editing = Editing::Browse;
                    self.message = Some(("Kept.".into(), Tone::PLAIN));
                    Outcome::Redraw
                }
                _ => Outcome::Ignored,
            },
        }
    }

    /// Binds `chord` to `command`, replacing or adding to its keys (the
    /// guest's `bind`).
    fn bind(&mut self, command: Command, chord: KeyChord, add: bool, settings: &mut Settings) -> Outcome {
        let mut keymap = Keymap::from_overrides(&settings.keys);
        let taken = if add { keymap.add(command, chord) } else { keymap.replace(command, chord) };
        let keys = keycaps(chord).join("+");
        self.message = Some(match taken {
            Some(other) => (format!("{keys} moved from \u{201C}{}\u{201D}.", crate::mux::keymap::label(other)), Tone::PLAIN),
            None => (format!("{keys} saved."), Tone::PLAIN),
        });
        self.editing = Editing::Browse;
        self.save_keys(command.name(), &keymap, settings)
    }

    /// Takes the key map's overrides as the guest saves them, and asks the
    /// server to save them and rebuild its keys.
    fn save_keys(&mut self, name: &str, keymap: &Keymap, settings: &mut Settings) -> Outcome {
        settings.keys = keymap.overrides();
        let chords: Vec<String> = Command::from_name(name).map(|command| keymap.chords(command).iter().map(KeyChord::text).collect()).unwrap_or_default();
        Outcome::Act(Action::Rebind(name.to_owned(), chords))
    }

    /// A pointer event the client did not answer itself: a press outside
    /// the panel closes the menu.
    pub fn pointer(&mut self, pointer: &Pointer, view: &View, settings: &mut Settings) -> Outcome {
        let rect = self.surface(view, settings).panel.rect;
        let (col, row) = (i32::from(pointer.pos.col), i32::from(pointer.pos.row));
        let inside = (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row);
        match pointer.action {
            PointerAction::Press if !inside && pointer.button != Button::None => Outcome::Closed,
            _ => Outcome::Ignored,
        }
    }

    /// A click on the panel's target `action` (`PanelAction`). On the Keys
    /// page a click selects a command and a click on the selected one
    /// changes its keys, as the guest's list.
    pub fn action(&mut self, action: u32, view: &View, settings: &mut Settings) -> Outcome {
        let _ = view;
        if !actions(&self.entries(settings)).contains(&action) {
            return Outcome::Ignored;
        }
        if self.page() == Page::Keys {
            if self.editing != Editing::Browse {
                return Outcome::Ignored;
            }
            if action != self.selected() {
                self.set_selected(action);
                self.message = None;
                return Outcome::Redraw;
            }
        }
        self.set_selected(action);
        self.pick(action, settings)
    }

    /// The pointer is over target `action` (`PanelSelect`).
    pub fn select(&mut self, action: u32, settings: &Settings) -> Outcome {
        if self.selected() == action || !actions(&self.entries(settings)).contains(&action) {
            return Outcome::Ignored;
        }
        self.set_selected(action);
        Outcome::Redraw
    }

    fn set_selected(&mut self, action: u32) {
        if let Some((_, selected)) = self.pages.last_mut() {
            *selected = action;
        }
    }

    fn pick(&mut self, action: u32, settings: &mut Settings) -> Outcome {
        let toggle = |settings: &mut Settings, change: fn(&mut Settings)| {
            change(settings);
            Outcome::Changed
        };
        match action {
            SETTINGS => self.open_page(Page::Settings),
            KEYS => self.open_page(Page::Keys),
            CLOUD => self.open_page(Page::Cloud),
            DETACH => Outcome::Act(Action::Detach),
            QUIT => Outcome::Act(Action::Quit),
            LAYOUT => Outcome::Act(Action::SetLayout(match settings.layout {
                LayoutMode::Tiling => LayoutMode::Cosmoja,
                LayoutMode::Cosmoja => LayoutMode::Tiling,
            })),
            // Boxy is Tiling's option: Cosmoja's windows float.
            BOXY if settings.layout != LayoutMode::Tiling => Outcome::Ignored,
            BOXY => toggle(settings, |settings| settings.boxy = !settings.boxy),
            TRANSPARENCY => toggle(settings, |settings| settings.transparency = if settings.transparency == 0 { Settings::TRANSPARENT } else { 0 }),
            // Frosted is Transparency's option: nothing to frost on solid glass.
            FROSTED if settings.transparency == 0 => Outcome::Ignored,
            FROSTED => toggle(settings, |settings| settings.glass = !settings.glass),
            WALLPAPER => toggle(settings, Settings::next_wallpaper),
            REDUCED_MOTION => toggle(settings, |settings| settings.reduced_motion = !settings.reduced_motion),
            RESTORE => toggle(settings, |settings| settings.restore = !settings.restore),
            // Restore's options, greyed while nothing is restored.
            RESUME | SCROLLBACK if !settings.restore => Outcome::Ignored,
            RESUME => toggle(settings, |settings| settings.resume_commands = !settings.resume_commands),
            SCROLLBACK => toggle(settings, |settings| settings.keep_text = !settings.keep_text),
            GUI_APPS => toggle(settings, |settings| settings.gui_apps = !settings.gui_apps),
            TELEMETRY => toggle(settings, |settings| settings.telemetry = !settings.telemetry),
            AGENT => Outcome::Act(Action::AgentSettings),
            HOT_CORNER => toggle(settings, |settings| settings.hot_corner = !settings.hot_corner),
            SIDE_OVERLAY => toggle(settings, |settings| settings.side_chat_overlay = !settings.side_chat_overlay),
            ZYDRA_COLORS => toggle(settings, |settings| settings.zydra_colors = !settings.zydra_colors),
            START => toggle(settings, |settings| {
                settings.start = match settings.start {
                    Start::Zpkm => Start::Shell,
                    Start::Shell => Start::Zpkm,
                }
            }),
            action if (CLOUD_FIRST..CLOUD_FIRST + CLOUD_ROWS.len() as u32).contains(&action) => {
                Outcome::Act(Action::OpenUrl(CLOUD_ROWS[(action - CLOUD_FIRST) as usize].1.to_owned()))
            }
            action if self.page() == Page::Browser && action >= EDITOR_FIRST => match self.editors.get((action - EDITOR_FIRST) as usize) {
                Some(editor) => Outcome::Act(Action::Run(editor.clone())),
                None => Outcome::Ignored,
            },
            action if matches!(self.page(), Page::Browser | Page::Gui) && action >= INSTALL_FIRST => match self.installs.get((action - INSTALL_FIRST) as usize) {
                Some(install) => Outcome::Act(Action::Prefill(install.line.to_owned())),
                None => Outcome::Ignored,
            },
            action => match command_of(action) {
                Some(command) if self.page() == Page::Keys => self.capture(command, false),
                _ => Outcome::Ignored,
            },
        }
    }

    fn open_page(&mut self, page: Page) -> Outcome {
        self.push(page);
        Outcome::Redraw
    }

    pub fn model(&self, view: &View, settings: &Settings) -> PanelModel {
        self.surface(view, settings).model.unwrap_or_default()
    }

    /// The open page as a panel over the desktop.
    pub fn surface(&self, view: &View, settings: &Settings) -> Surface {
        let page = self.page();
        let entries = self.entries(settings);
        let title = match page {
            // The guest's main menu has no title row.
            Page::Main => "",
            Page::Settings => "Settings",
            Page::Keys => "Keys \u{00B7} saved on this computer",
            Page::Cloud => "Cloud desktop",
            Page::Browser if self.code => "Code",
            Page::Browser => "Web browser",
            Page::Gui => "GUI apps (preview)",
        };
        let kind = match page {
            Page::Settings => PanelKind::SETTINGS,
            Page::Keys => PanelKind::KEYS,
            Page::Main | Page::Cloud | Page::Browser | Page::Gui => PanelKind::MENU,
        };
        let back = if self.pages.len() > 1 { "back" } else { "close" };
        let nav = list::nav_hints(back);
        let keys_hints: [Hint<'_>; 5];
        let (hints, message): (&[Hint<'_>], Option<(String, Tone)>) = match (page, self.editing) {
            // A refused chord says why until the next one comes.
            (Page::Keys, Editing::Capture { command, add }) => (
                &CAPTURE_HINTS,
                self.message.clone().or_else(|| {
                    let prompt = if add { "Press another" } else { "Press the new" };
                    Some((format!("{prompt} key for \u{201C}{}\u{201D}: hold Alt, Ctrl or Super with it.", crate::mux::keymap::label(command)), Tone::ACCENT))
                }),
            ),
            (Page::Keys, Editing::Conflict { chord, other, .. }) => (
                &CONFLICT_HINTS,
                Some((format!("{} already does \u{201C}{}\u{201D}.", keycaps(chord).join("+"), crate::mux::keymap::label(other)), Tone::DANGER)),
            ),
            (Page::Keys, Editing::Browse) => {
                keys_hints = [(&["\u{21B5}"], "change"), (&["a"], "add"), (&["\u{232B}"], "remove"), (&["r"], "reset"), (&["esc"], back)];
                (&keys_hints, self.message.clone())
            }
            (Page::Browser, _) => (&BROWSER_HINTS, None),
            _ => (&nav, None),
        };
        let message = message.as_ref().map(|(text, tone)| (text.as_str(), *tone));
        let body = match page {
            Page::Browser if self.code => Some(code_body()),
            Page::Browser => Some(browser_body()),
            Page::Gui => Some(gui_body(self.installs.is_empty())),
            _ => None,
        };
        let page = ListPage { message, body: body.as_deref(), width: body.as_ref().map(|_| BROWSER_WIDTH), ..ListPage::new(MENU_PANEL, kind, title, &entries, Some(self.selected()), hints) };
        list::surface(&page, view.screen, &view.theme, view.boxy)
    }
}

/// The command a Keys page row stands for.
fn command_of(action: u32) -> Option<Command> {
    Command::ALL.get(usize::try_from(action.checked_sub(KEYS_FIRST)?).ok()?).copied()
}

fn actions(entries: &[ModelEntry]) -> Vec<u32> {
    list::actions(entries)
}

fn check(on: bool) -> Check {
    if on { Check::ON } else { Check::OFF }
}

/// The browser card's width: its longest install command on one row.
const BROWSER_WIDTH: u16 = 84;
const BROWSER_HINTS: [Hint<'static>; 3] = [(&["\u{21B5}"], "type it in a new terminal"), (&["\u{2191}", "\u{2193}"], "move"), (&["esc"], "close")];

/// The browser card's words: what the launcher runs, what Enter does,
/// and the setting that names another browser.
fn browser_body() -> String {
    let path = crate::settings::path().map(|path| {
        let shown = path.display().to_string();
        match std::env::var("HOME") {
            Ok(home) if !home.is_empty() && shown.strip_prefix(home.trim_end_matches('/')).is_some_and(|rest| rest.starts_with('/')) => format!("~{}", &shown[home.trim_end_matches('/').len()..]),
            _ => shown,
        }
    });
    let path = path.as_deref().unwrap_or(crate::settings::FILE);
    format!(
        "Web pages open in a terminal browser, in a window on this desktop. There is none on this computer yet.\n\
         Enter types an install command in a new terminal, so you see what runs before it runs. Once it is installed, Alt+P and Web browser open it.\n\
         Using another browser? Set browser in {path}, for example browser = \"carbonyl\"."
    )
}

/// The Code card's words: how to add terminal-code, or with tode here but
/// no code-server it can start (NixOS without nix-ld), how to add one.
fn code_body() -> String {
    if browser::on_path("tode").is_some() && browser::tode_lacks_code_server() {
        return "Code opens VS Code in a window on this desktop through tode. On NixOS the code-server tode downloads does not start without programs.nix-ld.\nInstall code-server from nixpkgs: Zydra hands it to tode (TODE_CODE_SERVER) once it is on PATH. Enter types the command in a new terminal, so you see what runs before it runs.".to_owned();
    }
    "Code opens VS Code in a window on this desktop, drawn as real pixels by terminal-code (tode), in the folder of the window you were in. It is not installed on this computer yet.\nEnter types the install command in a new terminal, so you see what runs before it runs. Once it is installed, Alt+P and Code open it.".to_owned()
}

/// The GUI apps card's words: what apps in tiles are, Capture a window,
/// and that the switch (also in Settings) turns them on; `xvfb`: Xvfb is
/// here, else the rows below say how to install it.
fn gui_body(xvfb: bool) -> String {
    let need = if xvfb { "" } else { "\nApps run on Xvfb, which is not on this computer yet: Enter on a row below types its install command in a new terminal." };
    format!(
        "GUI apps such as Firefox or GIMP can open in a tile on this desktop. Zydra starts each one on a private X display (Xvfb) only you can reach, shows its picture in the tile and passes your pointer, keys and clipboard to it. Nothing opens on your own screen.\n\
         On a Wayland desktop, Capture a window shows a window already open there, once your desktop asks which one to share (it needs gst-launch-1.0 with PipeWire).\n\
         It is a preview, so it starts off. Turn it on here or in Settings, then Alt+P lists your apps under Apps.{need}"
    )
}

/// A page's items.
fn entries(page: Page, settings: &Settings, recipe: Option<&str>, editing: Editing, installs: &[Install], editors: &[String]) -> Vec<ModelEntry> {
    let item = list::item;
    match page {
        Page::Main => {
            let mut settings_row = item(SETTINGS, "Settings", "", Symbol::GEAR, &[","]);
            settings_row.submenu = true;
            let mut keys = item(KEYS, "Keys", "see and change your keys", Symbol(0), &["/"]);
            keys.submenu = true;
            let mut cloud = item(CLOUD, "Cloud desktop", "try one, plans", Symbol::GLOBE, &["c"]);
            cloud.submenu = true;
            let mut detach = item(DETACH, "Detach", "shells keep running", Symbol::EXIT, &["d"]);
            detach.tone = Tone::DANGER;
            let mut quit = item(QUIT, "Quit Zydra", "closes every shell", Symbol::POWER, &["q"]);
            quit.tone = Tone::DANGER;
            vec![settings_row, keys, cloud, list::separator(), detach, quit]
        }
        Page::Settings => {
            let value = |action: u32, label: &str, value: &str| ModelEntry { value: value.to_owned(), ..item(action, label, "", Symbol(0), &[]) };
            let switch = |action: u32, label: &str, on: bool| ModelEntry { check: check(on), ..item(action, label, "", Symbol(0), &[]) };
            let transparent = settings.transparency > 0;
            let layout = match settings.layout {
                LayoutMode::Tiling => "Tiling",
                LayoutMode::Cosmoja => "Cosmoja",
            };
            let mut entries = vec![
                list::heading("Desktop look"),
                value(LAYOUT, "Layout", layout),
                switch(ZYDRA_COLORS, "Zydra colours", settings.zydra_colors),
                // Tiling's option, greyed under Cosmoja.
                ModelEntry { enabled: settings.layout == LayoutMode::Tiling, ..switch(BOXY, "  Boxy tiles", settings.boxy) },
                switch(TRANSPARENCY, "Transparency", transparent),
                // Transparency's option, greyed while the glass is solid.
                ModelEntry { enabled: transparent, ..switch(FROSTED, "  Frosted", settings.glass) },
                value(WALLPAPER, "Wallpaper", settings.wallpaper_title()),
                switch(REDUCED_MOTION, "Reduced motion", settings.reduced_motion),
                list::separator(),
                switch(RESTORE, "Restore my windows after a restart", settings.restore),
                // Restore's options, greyed while it is off.
                ModelEntry { enabled: settings.restore, ..switch(RESUME, "  Reopen my commands", settings.resume_commands) },
                ModelEntry { enabled: settings.restore, ..switch(SCROLLBACK, "  Keep terminal text", settings.keep_text) },
                switch(GUI_APPS, "GUI apps in tiles (preview)", settings.gui_apps),
                list::separator(),
                value(AGENT, "Agent", "model, memory, notes, tools"),
                // The side chat: the hot corner (owner, 2026-12-21) and what
                // Alt+Shift+S opens.
                switch(HOT_CORNER, "  Top-left corner opens the chat", settings.hot_corner),
                value(SIDE_OVERLAY, "  Alt+Shift+S chat", if settings.side_chat_overlay { "over windows" } else { "beside" }),
            ];
            // What a fresh desktop opens, where ZPKM is installed (plain
            // Zydra always opens a terminal).
            if crate::settings::zpkm_installed() {
                entries.push(value(START, "  At start", match settings.start {
                    Start::Zpkm => "chat, calendar, brain",
                    Start::Shell => "a terminal",
                }));
            }
            // An environment switch keeps it off whatever the row says.
            let note = crate::telemetry::off_anyway().map_or_else(|| "no account, no ID".to_owned(), |off| format!("off: {}", off.reason()));
            entries.extend([list::separator(), ModelEntry { note, ..switch(TELEMETRY, "Daily usage report", settings.telemetry) }]);
            entries
        }
        Page::Keys => keys(settings, editing),
        Page::Cloud => {
            let mut entries = Vec::new();
            if let Some(recipe) = recipe {
                entries.push(list::heading(&format!("{recipe} needs a cloud desktop")));
            }
            for (index, ((label, _), note)) in CLOUD_ROWS.iter().zip(CLOUD_NOTES).enumerate() {
                entries.push(item(CLOUD_FIRST + index as u32, label, note, Symbol(0), &[]));
            }
            entries.push(list::separator());
            entries.push(list::heading(CLOUD_SSH));
            entries
        }
        Page::Browser => {
            let mut entries = Vec::new();
            for (index, install) in installs.iter().enumerate() {
                entries.push(list::heading(install.what));
                entries.push(ModelEntry { value: install.manager.to_owned(), ..item(INSTALL_FIRST + index as u32, install.line, "", Symbol(0), &[]) });
            }
            if !editors.is_empty() {
                entries.push(list::separator());
                entries.push(list::heading("Or open the folder in"));
                for (index, editor) in editors.iter().enumerate() {
                    entries.push(item(EDITOR_FIRST + index as u32, editor, "", Symbol(0), &[]));
                }
            }
            entries
        }
        Page::Gui => {
            let mut entries = vec![ModelEntry { check: check(settings.gui_apps), ..item(GUI_APPS, "GUI apps in tiles", "", Symbol::APPS, &[]) }];
            if !installs.is_empty() {
                entries.push(list::separator());
            }
            for (index, install) in installs.iter().enumerate() {
                entries.push(list::heading(install.what));
                entries.push(ModelEntry { value: install.manager.to_owned(), ..item(INSTALL_FIRST + index as u32, install.line, "", Symbol(0), &[]) });
            }
            entries
        }
    }
}

/// The command list by area, each command with its first chord as key
/// chips and its other chords as the value, "changed" when they are not
/// the defaults, and what the editor is doing on its row.
fn keys(settings: &Settings, editing: Editing) -> Vec<ModelEntry> {
    let keymap = Keymap::from_overrides(&settings.keys);
    let mut entries = Vec::new();
    for area in AREAS {
        entries.push(list::heading(area.label()));
        for (index, command) in Command::ALL.iter().enumerate().filter(|(_, command)| command.area() == area) {
            let chords = keymap.chords(*command);
            let caps = chords.first().map(|chord| keycaps(*chord)).unwrap_or_default();
            let caps: Vec<&str> = caps.iter().map(String::as_str).collect();
            let note = if keymap.is_default(*command) { "" } else { "changed" };
            let mut entry = list::item(KEYS_FIRST + index as u32, crate::mux::keymap::label(*command), note, Symbol(0), &caps);
            let (value, tone) = match editing {
                Editing::Capture { command: target, .. } if target == *command => ("press the keys\u{2026}".to_owned(), Tone::ACCENT),
                Editing::Conflict { command: target, .. } if target == *command => ("in use".to_owned(), Tone::DANGER),
                _ if chords.is_empty() => ("not set".to_owned(), Tone::PLAIN),
                _ => (chords[1..].iter().map(|chord| keycaps(*chord).join("+")).collect::<Vec<_>>().join(", "), Tone::PLAIN),
            };
            if tone != Tone::PLAIN {
                entry.shortcut.clear();
            }
            entry.value = value;
            entry.tone = tone;
            entries.push(entry);
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::Screen;
    use zydra_proto::input::PointerPos;
    use zydra_proto::scene::Decoration;

    fn key(name: &str) -> Key {
        Key { key: name.into(), code: String::new(), mods: 0, text: String::new(), action: KeyAction::Press }
    }

    fn chord_key(name: &str, mods: u8) -> Key {
        Key { key: name.into(), code: String::new(), mods, text: String::new(), action: KeyAction::Press }
    }

    fn view() -> View<'static> {
        View { rows: &[], active_row: 0, layout: LayoutMode::Tiling, screen: Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 }, theme: zydra_desktop_paint::palette::Colors::DEFAULT, now_unix: 0, boxy: false }
    }

    /// The settings file the server would write after the menu changed
    /// `settings` from the defaults, read back: the same settings, the
    /// template's comments still there.
    fn saved_and_read_back(name: &str, settings: &Settings) -> (Settings, String) {
        let dir = std::env::temp_dir().join(format!("zydra-menu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(crate::settings::FILE);
        let start = crate::settings::load(&path).settings;
        crate::settings::save(&path, settings, &start.changed(settings)).unwrap();
        let read = (crate::settings::load(&path).settings, std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        read
    }

    fn shown(menu: &Menu, settings: &Settings) -> String {
        list::text(&menu.surface(&view(), settings).panel).join("\n")
    }

    /// Boxy tiles (owner, 2026-12-20: "make our current rounded UIs like
    /// alt+p also edge-to-edge and boxy ... staying above [the bottom bar]
    /// kind of like legos"): the menu and the launcher are columns flush
    /// with the screen's right edge, from the top row to the status bar,
    /// never over it; off, they keep their place.
    #[test]
    fn boxy_docks_the_menu_and_the_launcher_at_the_right_edge_above_the_bar() {
        let settings = Settings::default();
        let boxy = View { boxy: true, ..view() };
        let (cols, rows) = (i32::from(boxy.screen.cols), i32::from(boxy.screen.rows));
        let menu = Menu::open(Page::Main).surface(&boxy, &settings).panel.rect;
        let launcher = crate::mux::ui::launcher::Launcher::open(&settings, &std::collections::BTreeMap::new()).surface(&boxy, &settings).panel.rect;
        for rect in [menu, launcher] {
            assert_eq!((rect.top, rect.left + i32::from(rect.width), rect.top + i32::from(rect.height)), (0, cols, rows - 1), "flush, down to the bar: {rect:?}");
        }
        let menu = Menu::open(Page::Main).surface(&view(), &settings).panel.rect;
        assert!(menu.top > 0 && menu.left + i32::from(menu.width) < cols, "centred when off: {menu:?}");
    }

    /// The main page as the guest lays its menu out on a tall screen: no
    /// title, a blank row between items, the rule before Detach a hairline
    /// in its own blank row, the footer's hairline, the selection inset.
    #[test]
    fn the_main_page_has_the_guests_spacing_and_hairlines() {
        let menu = Menu::open(Page::Main);
        let surface = menu.surface(&view(), &Settings::default());
        let rows = list::text(&surface.panel);
        let at = |words: &str| rows.iter().position(|row| row.contains(words)).unwrap_or_else(|| panic!("{words}: {rows:#?}"));
        assert!(rows[0].trim().is_empty(), "the blank top row: {rows:#?}");
        assert_eq!(at("Keys") - at("Settings"), 2, "{rows:#?}");
        assert_eq!(at("Detach") - at("Cloud desktop"), 2, "the rule takes the blank row: {rows:#?}");
        let rule = (at("Cloud desktop") + 1) as u16;
        assert!(rows[usize::from(rule)].trim().is_empty(), "no glyphs where the hairline is: {rows:#?}");
        let decorations = &surface.detail.decorations;
        assert!(decorations.iter().any(|decoration| matches!(decoration, Decoration::Rule { row, .. } if *row == rule)), "{decorations:?}");
        assert!(decorations.iter().any(|decoration| matches!(decoration, Decoration::Edge { row, .. } if usize::from(*row) == rows.len() - 1)), "{decorations:?}");
        let selection = decorations.iter().find_map(|decoration| match decoration {
            Decoration::Selection { rect, tone, .. } => Some((*rect, *tone)),
            _ => None,
        });
        assert_eq!(selection.map(|(rect, tone)| (rect.left, rect.width, tone)), Some((1, surface.panel.rect.width - 2, Tone::ACCENT)));
    }

    #[test]
    fn main_has_detach_and_quit_by_letter_arrows_and_enter() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::open(Page::Main);
        let shown = list::text(&menu.surface(&view, &settings).panel);
        for words in ["Settings", "Keys", "Cloud desktop", "Detach", "Quit Zydra", "open", "close"] {
            assert!(shown.iter().any(|row| row.contains(words)), "{words}: {shown:#?}");
        }
        assert_eq!(menu.key(&key("d"), &view, &mut settings), Outcome::Act(Action::Detach));
        assert_eq!(menu.key(&key("q"), &view, &mut settings), Outcome::Act(Action::Quit));
        // From Settings, down four rows is Quit.
        let mut menu = Menu::open(Page::Main);
        for _ in 0..4 {
            assert_eq!(menu.key(&key("ArrowDown"), &view, &mut settings), Outcome::Redraw);
        }
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Act(Action::Quit));
        assert_eq!(menu.key(&key("ArrowDown"), &view, &mut settings), Outcome::Redraw, "it wraps");
        assert_eq!(menu.selected(), SETTINGS);
        assert_eq!(menu.key(&Key { action: KeyAction::Release, ..key("d") }, &view, &mut settings), Outcome::Ignored);
        assert_eq!(menu.key(&key("Escape"), &view, &mut settings), Outcome::Closed);
        assert!(Action::Quit.closes_panel() && !Action::Rebind(String::new(), Vec::new()).closes_panel());
    }

    #[test]
    fn pages_open_and_esc_goes_back() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::open(Page::Main);
        assert_eq!(menu.key(&key("c"), &view, &mut settings), Outcome::Redraw);
        assert_eq!(menu.page(), Page::Cloud);
        let shown = list::text(&menu.surface(&view, &settings).panel).join("\n");
        for (words, _) in CLOUD_ROWS {
            assert!(shown.contains(words), "{shown}");
        }
        assert!(shown.contains("15 minutes, no sign-up") && shown.contains(CLOUD_SSH) && shown.contains("back"), "{shown}");
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Act(Action::OpenUrl(CLOUD_ROWS[0].1.into())));
        assert_eq!(menu.key(&key("Escape"), &view, &mut settings), Outcome::Redraw);
        assert_eq!(menu.page(), Page::Main);
        assert_eq!(menu.key(&key(","), &view, &mut settings), Outcome::Redraw);
        assert_eq!(menu.page(), Page::Settings);
        let mut cloud = Menu::cloud(Some("Minecraft server".into()));
        assert!(list::text(&cloud.surface(&view, &settings).panel).iter().any(|row| row.contains("Minecraft server needs a cloud desktop")));
        // The bar's Cloud item opens the page over Main.
        assert_eq!(cloud.key(&key("Escape"), &view, &mut settings), Outcome::Redraw);
        assert_eq!(cloud.page(), Page::Main);
    }

    #[test]
    fn clicks_pick_their_row_hover_selects_and_a_press_outside_closes() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::open(Page::Main);
        let surface = menu.surface(&view, &settings);
        assert_eq!(surface.panel.selected, Some(SETTINGS));
        let quit = surface.panel.targets.iter().find(|target| target.action == QUIT).unwrap();
        assert_eq!(menu.select(quit.action, &settings), Outcome::Redraw);
        assert_eq!(menu.surface(&view, &settings).panel.selected, Some(QUIT));
        assert_eq!(menu.action(DETACH, &view, &mut settings), Outcome::Act(Action::Detach));
        assert_eq!(menu.action(999, &view, &mut settings), Outcome::Ignored);
        let press = |col, row| Pointer { pos: PointerPos { col, row, ..PointerPos::default() }, button: Button::Left, action: PointerAction::Press, ..Pointer::default() };
        let rect = surface.panel.rect;
        assert_eq!(menu.pointer(&press(rect.left as u16 + 1, rect.top as u16 + 1), &view, &mut settings), Outcome::Ignored);
        assert_eq!(menu.pointer(&press(0, 0), &view, &mut settings), Outcome::Closed);
        // The model carries the same rows for a client that draws them.
        let model = menu.model(&view, &settings);
        assert_eq!(model.panel, MENU_PANEL);
        assert!(model.entries.iter().any(|entry| entry.label == "Quit Zydra" && entry.tone == Tone::DANGER && entry.shortcut == ["q"]));
    }

    /// The launcher's "GUI apps (preview)" card: what apps in tiles are,
    /// the switch that turns them on, and Xvfb's install rows when it is
    /// missing, each typed into a new terminal.
    #[test]
    fn the_gui_apps_card_turns_apps_in_tiles_on_and_offers_xvfb() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::gui_help();
        menu.installs = vec![Install { manager: "apt", line: "sudo apt install xvfb", what: "Xvfb: a private X display for apps" }];
        let text = shown(&menu, &settings);
        for words in ["GUI apps (preview)", "Firefox", "GUI apps in tiles", "sudo apt install xvfb"] {
            assert!(text.contains(words), "{words}: {text}");
        }
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Changed, "the switch is first");
        assert!(settings.gui_apps);
        assert_eq!(menu.action(INSTALL_FIRST, &view, &mut settings), Outcome::Act(Action::Prefill("sudo apt install xvfb".into())));
        assert_eq!(menu.key(&key("Escape"), &view, &mut settings), Outcome::Closed);
    }

    #[test]
    fn the_settings_page_has_the_guests_look_rows_and_each_one_changes_its_setting() {
        let (view, mut settings) = (view(), Settings { zydra_colors: false, ..Settings::default() });
        let mut menu = Menu::open(Page::Settings);
        let text = shown(&menu, &settings);
        for words in ["Desktop look", "Layout", "Tiling", "Transparency", "Frosted", "Wallpaper", "Jacaranda", "Reduced motion", "Restore my windows after a restart", "Reopen my commands", "Keep terminal text"] {
            assert!(text.contains(words), "{words}: {text}");
        }
        assert_eq!(menu.action(WALLPAPER, &view, &mut settings), Outcome::Changed);
        assert_eq!(settings.wallpaper_id(), "lavender");
        assert!(shown(&menu, &settings).contains("Lavender"));
        assert_eq!(menu.action(FROSTED, &view, &mut settings), Outcome::Changed);
        assert_eq!(settings.glass_mode(), zydra_proto::cosmoja::Glass::Clear);
        assert_eq!(menu.action(TRANSPARENCY, &view, &mut settings), Outcome::Changed);
        assert_eq!(settings.glass_mode(), zydra_proto::cosmoja::Glass::Solid);
        // Frosted greys out on solid glass: not a target any more.
        assert_eq!(menu.action(FROSTED, &view, &mut settings), Outcome::Ignored);
        assert!(!menu.surface(&view, &settings).panel.targets.iter().any(|target| target.action == FROSTED));
        assert_eq!(menu.action(REDUCED_MOTION, &view, &mut settings), Outcome::Changed);
        assert!(settings.reduced_motion);
        assert_eq!(menu.action(RESUME, &view, &mut settings), Outcome::Changed);
        assert!(!settings.resume_commands);
        assert_eq!(menu.action(SCROLLBACK, &view, &mut settings), Outcome::Changed);
        assert!(settings.keep_text);
        // Restore off greys its options out.
        assert_eq!(menu.action(RESTORE, &view, &mut settings), Outcome::Changed);
        assert!(!settings.restore);
        assert_eq!(menu.action(SCROLLBACK, &view, &mut settings), Outcome::Ignored);
        assert!(!menu.surface(&view, &settings).panel.targets.iter().any(|target| target.action == RESUME));
        assert_eq!(menu.action(GUI_APPS, &view, &mut settings), Outcome::Changed);
        assert!(settings.gui_apps);
        // The server switches the layout and keeps it in the settings.
        assert_eq!(menu.action(LAYOUT, &view, &mut settings), Outcome::Act(Action::SetLayout(LayoutMode::Cosmoja)));
        assert_eq!(settings.layout, LayoutMode::Tiling);
        // The menu only changed `settings`; the server saves them, and they
        // read back the same.
        let (read, text) = saved_and_read_back("look", &settings);
        assert_eq!(read, settings);
        assert!(text.contains("\nwallpaper = \"lavender\"\n") && text.contains("\n# Fewer animations.\nreduced_motion = true\n"), "{text}");
    }

    fn action_of(command: Command) -> u32 {
        KEYS_FIRST + Command::ALL.iter().position(|listed| *listed == command).unwrap() as u32
    }

    #[test]
    fn the_keys_page_lists_every_command_under_its_area_with_its_chords() {
        let settings = Settings::default();
        let menu = Menu::open(Page::Keys);
        let entries = menu.entries(&settings);
        for command in Command::ALL {
            let entry = entries.iter().find(|entry| entry.action == action_of(command)).unwrap();
            assert_eq!(entry.label, crate::mux::keymap::label(command));
            let heading = entries[..entries.iter().position(|listed| listed.action == entry.action).unwrap()].iter().rev().find(|listed| listed.kind == zydra_proto::scene::EntryKind::HEADING).unwrap();
            assert_eq!(heading.label, command.area().label(), "{command:?}");
        }
        let focus_left = entries.iter().find(|entry| entry.action == action_of(Command::FocusLeft)).unwrap();
        assert_eq!(focus_left.shortcut, ["alt", "h"]);
        assert_eq!(focus_left.value, "alt+\u{2190}", "the other default chord");
        let text = shown(&menu, &settings);
        assert!(text.contains("change") && text.contains("reset") && text.contains("saved on this computer"), "{text}");
    }

    #[test]
    fn enter_then_a_chord_rebinds_a_command_and_leaves_the_saving_to_the_server() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::open(Page::Keys);
        menu.set_selected(action_of(Command::FocusLeft));
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Redraw);
        assert!(shown(&menu, &settings).contains("Press the new key"), "{}", shown(&menu, &settings));
        // A plain key is refused; Alt+Shift+Z is the client's own.
        assert_eq!(menu.key(&key("y"), &view, &mut settings), Outcome::Redraw);
        assert!(shown(&menu, &settings).contains("Hold Alt, Ctrl or Super"));
        assert_eq!(menu.key(&chord_key("z", mods::ALT | mods::SHIFT), &view, &mut settings), Outcome::Redraw);
        assert!(shown(&menu, &settings).contains("host menu"));
        let outcome = menu.key(&chord_key("y", mods::ALT), &view, &mut settings);
        assert_eq!(outcome, Outcome::Act(Action::Rebind("focus-left".into(), vec!["alt+y".into()])));
        assert_eq!(settings.keys.get("focus-left"), Some(&vec!["alt+y".to_owned()]));
        let (read, _) = saved_and_read_back("rebind", &settings);
        assert_eq!(read.keys, settings.keys);
        let text = shown(&menu, &settings);
        assert!(text.contains("alt+y saved.") && text.contains("changed"), "{text}");
        // `a` adds a second chord; Backspace removes them; `r` resets.
        assert_eq!(menu.key(&key("a"), &view, &mut settings), Outcome::Redraw);
        assert_eq!(
            menu.key(&chord_key("u", mods::CTRL | mods::ALT), &view, &mut settings),
            Outcome::Act(Action::Rebind("focus-left".into(), vec!["alt+y".into(), "ctrl+alt+u".into()]))
        );
        assert_eq!(menu.key(&key("Backspace"), &view, &mut settings), Outcome::Act(Action::Rebind("focus-left".into(), vec![])));
        assert!(shown(&menu, &settings).contains("not set"));
        assert_eq!(menu.key(&key("r"), &view, &mut settings), Outcome::Act(Action::Rebind("focus-left".into(), vec!["alt+h".into(), "alt+left".into()])));
        assert!(settings.keys.is_empty(), "{:?}", settings.keys);
        // Esc cancels a capture; the page stays.
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Redraw);
        assert_eq!(menu.key(&key("Escape"), &view, &mut settings), Outcome::Redraw);
        assert_eq!(menu.page(), Page::Keys);
    }

    #[test]
    fn a_chord_another_command_holds_asks_before_it_moves() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::open(Page::Keys);
        menu.set_selected(action_of(Command::FocusLeft));
        menu.key(&key("Enter"), &view, &mut settings);
        // Alt+L is focus-right's.
        assert_eq!(menu.key(&chord_key("l", mods::ALT), &view, &mut settings), Outcome::Redraw);
        let text = shown(&menu, &settings);
        assert!(text.contains("already does") && text.contains(Command::FocusRight.label()) && text.contains("in use") && text.contains("keep it"), "{text}");
        assert_eq!(menu.key(&key("Escape"), &view, &mut settings), Outcome::Redraw);
        assert!(shown(&menu, &settings).contains("Kept."));
        assert!(settings.keys.is_empty());
        // Again, and Enter moves it here.
        menu.key(&key("Enter"), &view, &mut settings);
        menu.key(&chord_key("l", mods::ALT), &view, &mut settings);
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Act(Action::Rebind("focus-left".into(), vec!["alt+l".into()])));
        assert!(shown(&menu, &settings).contains("moved from"));
        let keymap = Keymap::from_overrides(&settings.keys);
        assert_eq!(keymap.command(chord::parse("alt+l").unwrap()), Some(Command::FocusLeft));
        assert_eq!(keymap.chords(Command::FocusRight).iter().map(KeyChord::text).collect::<Vec<_>>(), ["alt+right"]);
        // `R` puts every command back.
        assert_eq!(menu.key(&Key { mods: mods::SHIFT, ..key("R") }, &view, &mut settings), Outcome::Act(Action::Rebind(String::new(), vec![])));
        assert!(settings.keys.is_empty());
    }

    #[test]
    fn a_click_selects_a_command_and_a_second_click_changes_its_keys() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::open(Page::Keys);
        let target = action_of(Command::Fullscreen);
        assert_eq!(menu.action(target, &view, &mut settings), Outcome::Redraw);
        assert_eq!(menu.selected(), target);
        assert!(!shown(&menu, &settings).contains("press the keys"));
        assert_eq!(menu.action(target, &view, &mut settings), Outcome::Redraw);
        assert!(shown(&menu, &settings).contains("press the keys"));
        // A row's chord letters do not pick rows here.
        let mut menu = Menu::open(Page::Keys);
        let before = menu.selected();
        assert_eq!(menu.key(&key("h"), &view, &mut settings), Outcome::Ignored);
        assert_eq!(menu.selected(), before);
        assert_eq!(menu.key(&key("j"), &view, &mut settings), Outcome::Redraw);
        assert_ne!(menu.selected(), before);
    }

    /// The launcher's Web browser with none installed: a card on its own
    /// (Escape closes it) with the words, a row per install command for
    /// this computer's package managers and the setting that names one.
    #[test]
    fn the_browser_card_says_how_to_add_one() {
        let (view, mut settings) = (view(), Settings::default());
        let mut menu = Menu::browser_help();
        assert_eq!(menu.page(), Page::Browser);
        assert!(!menu.installs.is_empty());
        let surface = menu.surface(&view, &settings);
        assert_eq!(surface.panel.kind, PanelKind::MENU);
        assert!(surface.panel.glass);
        assert!(surface.panel.rect.width > 64, "commands fit on one row: {:?}", surface.panel.rect);
        let text = shown(&menu, &settings);
        assert!(text.contains("Web browser") && text.contains("terminal browser") && text.contains("browser = \"carbonyl\""), "{text}");
        for install in &menu.installs {
            assert!(text.contains(install.line) && text.contains(install.what), "{text}");
        }
        assert!(text.contains("type it in a new terminal"), "{text}");
        let line = menu.installs[0].line.to_owned();
        assert_eq!(menu.key(&key("Enter"), &view, &mut settings), Outcome::Act(Action::Prefill(line)));
        assert_eq!(menu.key(&key("Escape"), &view, &mut settings), Outcome::Closed);
    }
}
