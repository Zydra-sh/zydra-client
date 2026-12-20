// SPDX-License-Identifier: AGPL-3.0-only
//! Alt+P: the launcher. Its rows: Terminal (the guest's first row), Web
//! browser (the guest's WebKit row; here a terminal browser, `browser.rs`),
//! the terminal apps standing in for the guest's other app rows (Code,
//! Files, Git, System monitor, when one is installed), an address when the
//! field holds one, the GUI apps whose desktop entries match (Apps, when
//! they open in tiles by capture: `apps.rs`) and Capture a window (in a
//! Wayland session: `capture::portal`), then the commands on PATH
//! whose names match what is typed (as the guest's `compgen -c`, scanned
//! here once the first letter is typed). While GUI apps by capture are off
//! (a preview), one "GUI apps (preview)" row opens the card that says how
//! to turn them on ([`Action::GuiHelp`]).
//!
//! Web browser puts on the `browser` tag, as the guest's launcher does:
//! the field becomes an address bar (`https://` before it, the tag as a
//! keycap on the rule), its rows the typed address and a Google search,
//! and Backspace in the empty field takes the tag off. With no browser on
//! this computer Web browser asks the server for the card that says how to
//! add one ([`Action::BrowserHelp`]).
//!
//! Keys: typing filters, Backspace takes a letter back, Up and Down move,
//! Enter opens the selected row, Esc closes. A click opens its row
//! ([`Launcher::action`]).

use std::collections::{BTreeMap, BTreeSet};

use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, mods};
use zydra_proto::scene::{ModelEntry, PanelKind, PanelModel, Symbol};

use super::apps::{DesktopApp, desktop_apps};
use super::browser::{self, App, Browser};
use super::list::{self, ListPage};
use super::{Action, LAUNCHER_PANEL, Outcome, Surface, View};
use crate::settings::{AppUse, Settings};

const TERMINAL: u32 = 1;
const BROWSER: u32 = 2;
/// The terminal apps' rows, in `Launcher::apps` order.
const APPS_FIRST: u32 = 10;
/// The typed address, a search for the query, the browser's start page.
const OPEN_ADDRESS: u32 = 50;
const SEARCH: u32 = 51;
const START: u32 = 52;
/// "GUI apps (preview)" while GUI apps by capture are off (`Launcher::preview`).
const GUI_PREVIEW: u32 = 58;
/// "Capture a window" (`Launcher::share`).
const CAPTURE_WINDOW: u32 = 59;
/// The Apps rows: GUI apps by capture, in `Launcher::gui_matches` order.
const GUI_FIRST: u32 = 60;
/// Apps rows listed at most.
const MAX_GUI: usize = 40;
/// The Apps rows' icons are the scene's images from this id, in
/// `Launcher::gui_matches` order.
const ICON_FIRST: u32 = 1000;
const COMMANDS_FIRST: u32 = 100;
/// Commands listed at most.
const MAX_COMMANDS: usize = 30;

/// The query and its results.
#[derive(Clone, Debug, Default)]
pub struct Launcher {
    query: String,
    selected: u32,
    /// The commands on PATH, scanned at the first letter.
    commands: Option<Vec<String>>,
    /// What Web browser runs; None opens the card that says how to add one.
    browser: Option<Browser>,
    apps: Vec<App>,
    /// GUI apps open in tiles here (`capture::xvfb`).
    capture: bool,
    /// The GUI apps the desktop entries list, read when the launcher opens
    /// while GUI apps open in tiles (`apps.rs`).
    gui: Option<Vec<DesktopApp>>,
    /// How often and when each app was opened from here
    /// (`settings::load_app_use`): the most used come first.
    used: BTreeMap<String, AppUse>,
    /// "Capture a window" can work here: a Wayland session with the
    /// portal's ScreenCast reachable (`capture::gst`).
    share: bool,
    /// Linux with apps in tiles not working: the "GUI apps (preview)" row
    /// and its note (off, or on with no Xvfb), whose card says how to turn
    /// them on ([`Action::GuiHelp`]).
    preview: Option<&'static str>,
    /// The `browser` tag is on: the field is an address bar.
    tagged: bool,
}

impl Launcher {
    /// The launcher with the browser `settings` name (or the first one on
    /// PATH), the terminal apps installed here, and how often each app was
    /// opened from it.
    pub fn open(settings: &Settings, used: &BTreeMap<String, AppUse>) -> Self {
        let capture = crate::mux::capture::xvfb(settings).is_some();
        let preview = (cfg!(target_os = "linux") && !capture).then_some(if crate::mux::capture::wanted(settings) { "needs Xvfb" } else { "turned off" });
        Self {
            capture,
            share: crate::mux::capture::gst(settings).is_some(),
            preview,
            // Listed at once, not only once something is typed.
            gui: capture.then(desktop_apps),
            used: used.clone(),
            ..Self::with(Browser::find(&settings.browser), browser::apps())
        }
    }

    fn with(browser: Option<Browser>, apps: Vec<App>) -> Self {
        Self { query: String::new(), selected: TERMINAL, commands: None, browser, apps, tagged: false, gui: None, used: BTreeMap::new(), capture: false, share: false, preview: None }
    }

    pub fn key(&mut self, key: &Key, view: &View, settings: &mut Settings) -> Outcome {
        let _ = (view, settings);
        if key.action == KeyAction::Release {
            return Outcome::Ignored;
        }
        if key.mods & (mods::CTRL | mods::ALT | mods::SUPER) != 0 {
            return if key.mods & mods::CTRL != 0 && key.key.eq_ignore_ascii_case("c") { Outcome::Closed } else { Outcome::Ignored };
        }
        let actions = list::actions(&self.entries());
        let at = actions.iter().position(|action| *action == self.selected).unwrap_or(0) as isize;
        let step = |by: isize| actions.get((at + by).rem_euclid(actions.len().max(1) as isize) as usize).copied();
        let moved = match key.key.as_str() {
            "Escape" => return Outcome::Closed,
            "Enter" => return self.pick(self.selected),
            "ArrowUp" => step(-1),
            "ArrowDown" | "Tab" => step(1),
            // Backspace in the empty address bar takes the tag off.
            "Backspace" if self.tagged && self.query.is_empty() => {
                self.tagged = false;
                self.selected = BROWSER;
                return Outcome::Redraw;
            }
            "Backspace" => {
                self.query.pop();
                self.selected = self.first();
                return Outcome::Redraw;
            }
            _ if !key.text.is_empty() && !key.text.chars().any(char::is_control) => return self.text(&key.text),
            _ => None,
        };
        match moved {
            Some(action) => {
                self.selected = action;
                Outcome::Redraw
            }
            None => Outcome::Ignored,
        }
    }

    /// Typed or pasted text: it goes into the search.
    pub fn text(&mut self, text: &str) -> Outcome {
        self.query.extend(text.chars().filter(|char| !char.is_control()));
        self.selected = self.first();
        Outcome::Redraw
    }

    /// A pointer event the client did not answer itself: a press outside
    /// the panel closes the launcher.
    pub fn pointer(&mut self, pointer: &Pointer, view: &View, settings: &mut Settings) -> Outcome {
        let rect = self.surface(view, settings).panel.rect;
        let (col, row) = (i32::from(pointer.pos.col), i32::from(pointer.pos.row));
        let inside = (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row);
        match pointer.action {
            PointerAction::Press if !inside && pointer.button != Button::None => Outcome::Closed,
            _ => Outcome::Ignored,
        }
    }

    /// A click on the panel's target `action` (`PanelAction`).
    pub fn action(&mut self, action: u32) -> Outcome {
        if !list::actions(&self.entries()).contains(&action) {
            return Outcome::Ignored;
        }
        self.pick(action)
    }

    /// The pointer is over target `action` (`PanelSelect`).
    pub fn select(&mut self, action: u32) -> Outcome {
        if action == self.selected || !list::actions(&self.entries()).contains(&action) {
            return Outcome::Ignored;
        }
        self.selected = action;
        Outcome::Redraw
    }

    fn pick(&mut self, action: u32) -> Outcome {
        let open = |browser: Option<&Browser>, url: &str| match browser {
            Some(browser) => Outcome::Act(Action::Run(browser.command(url))),
            None => Outcome::Act(Action::BrowserHelp),
        };
        match action {
            TERMINAL => Outcome::Act(Action::OpenTerminal),
            CAPTURE_WINDOW if self.share => Outcome::Act(Action::CaptureWindow),
            GUI_PREVIEW if self.preview.is_some() => Outcome::Act(Action::GuiHelp),
            BROWSER if self.browser.is_some() => {
                self.tagged = true;
                self.query.clear();
                self.selected = START;
                Outcome::Redraw
            }
            BROWSER => Outcome::Act(Action::BrowserHelp),
            OPEN_ADDRESS => match browser::address(&self.query) {
                Some(url) => open(self.browser.as_ref(), &url),
                None => Outcome::Ignored,
            },
            SEARCH => open(self.browser.as_ref(), &browser::search(&self.query)),
            START => open(self.browser.as_ref(), browser::START_PAGE),
            action if (APPS_FIRST..APPS_FIRST + self.apps.len() as u32).contains(&action) => {
                match self.apps[(action - APPS_FIRST) as usize].program.as_str() {
                    // Code with no terminal-code, or a tode that has no
                    // code-server it can start: the card that says how to
                    // add it.
                    "" => Outcome::Act(Action::CodeHelp),
                    "tode" if browser::tode_lacks_code_server() => Outcome::Act(Action::CodeHelp),
                    program => Outcome::Act(Action::Run(program.to_owned())),
                }
            }
            action if (GUI_FIRST..GUI_FIRST + MAX_GUI as u32).contains(&action) => match self.gui_matches().get((action - GUI_FIRST) as usize) {
                Some(app) => Outcome::Act(Action::OpenApp(app.name.clone(), app.command.clone())),
                None => Outcome::Ignored,
            },
            action => match action.checked_sub(COMMANDS_FIRST).and_then(|index| self.matches().get(index as usize).copied()) {
                Some(command) => Outcome::Act(Action::Run(command.to_owned())),
                None => Outcome::Ignored,
            },
        }
    }

    /// The first row a query selects: under the tag the address, else the
    /// search (the start page with nothing typed); otherwise an address,
    /// then Terminal for its own name, then an app row whose name the query
    /// starts, then its best command, else Terminal.
    fn first(&mut self) -> u32 {
        let query = self.query.trim().to_lowercase();
        if self.tagged {
            return if query.is_empty() {
                START
            } else if browser::address(&query).is_some() {
                OPEN_ADDRESS
            } else {
                SEARCH
            };
        }
        if query.is_empty() {
            return TERMINAL;
        }
        if browser::address(&query).is_some() {
            return OPEN_ADDRESS;
        }
        if self.commands.is_none() {
            self.commands = Some(path_commands());
        }
        if self.gui.is_none() && self.capture {
            self.gui = Some(desktop_apps());
        }
        if "terminal".starts_with(&query) {
            return TERMINAL;
        }
        if let Some(action) = self.rows().into_iter().find(|(_, label, _)| label.to_lowercase().starts_with(&query)).map(|(action, ..)| action) {
            return action;
        }
        // An app the query names (a word of its name, "client" for
        // "Emacs (Client)"), before the commands.
        if let Some(index) = self.gui_matches().iter().position(|app| app.name.split_whitespace().any(|word| word.trim_start_matches(|char: char| !char.is_alphanumeric()).to_lowercase().starts_with(&query))) {
            return GUI_FIRST + index as u32;
        }
        if self.matches().is_empty() { TERMINAL } else { COMMANDS_FIRST }
    }

    /// Web browser and the app rows: action, label, note.
    fn rows(&self) -> Vec<(u32, &str, String)> {
        let note = self.browser.as_ref().map_or_else(|| "add one".to_owned(), |browser| browser.label.clone());
        let mut rows = vec![(BROWSER, "Web browser", note)];
        rows.extend(self.apps.iter().enumerate().map(|(index, app)| (APPS_FIRST + index as u32, app.label, if app.program.is_empty() { "add one".to_owned() } else { app.program.clone() })));
        if self.share {
            rows.push((CAPTURE_WINDOW, "Capture a window", "from your desktop".to_owned()));
        }
        if let Some(note) = self.preview {
            rows.push((GUI_PREVIEW, "GUI apps (preview)", note.to_owned()));
        }
        rows
    }

    /// Whether a row shows for the query: nothing typed, or a word of its
    /// label or note (the browser's words too) starts with it.
    fn row_matches(&self, action: u32, label: &str, note: &str) -> bool {
        let query = self.query.trim().to_lowercase();
        let extra = match action {
            BROWSER => "internet www url",
            GUI_PREVIEW => "apps capture window firefox gimp x11",
            _ => "",
        };
        query.is_empty() || [label, note, extra].iter().flat_map(|text| text.split_whitespace()).any(|word| word.to_lowercase().starts_with(&query))
    }

    /// The commands matching the query: names starting with it first, then
    /// names holding it, each in order.
    fn matches(&self) -> Vec<&str> {
        let query = self.query.trim();
        let Some(commands) = &self.commands else { return Vec::new() };
        if query.is_empty() || self.tagged {
            return Vec::new();
        }
        let starting = commands.iter().filter(|command| command.starts_with(query));
        let holding = commands.iter().filter(|command| !command.starts_with(query) && command.contains(query));
        starting.chain(holding).take(MAX_COMMANDS).map(String::as_str).collect()
    }

    /// The GUI apps whose name or note has a word the query starts; the
    /// row of the nth is `GUI_FIRST + n`.
    /// With nothing typed every app shows, as the guest's launcher lists
    /// its apps: the most used first, then the latest used, then by name.
    fn gui_matches(&self) -> Vec<&DesktopApp> {
        let query = self.query.trim().to_lowercase();
        let Some(gui) = &self.gui else { return Vec::new() };
        if self.tagged {
            return Vec::new();
        }
        let mut found: Vec<&DesktopApp> = gui
            .iter()
            .filter(|app| query.is_empty() || [&app.name, &app.note].iter().flat_map(|text| text.split_whitespace()).any(|word| word.trim_start_matches(|char: char| !char.is_alphanumeric()).to_lowercase().starts_with(&query)))
            .collect();
        // Stable: equal use keeps the name order.
        found.sort_by_key(|app| {
            let used = self.used.get(&app.name).copied().unwrap_or_default();
            (std::cmp::Reverse(used.count), std::cmp::Reverse(used.last))
        });
        found.truncate(MAX_GUI);
        found
    }

    /// The Apps rows' icons at `side` pixels, as the scene's images the
    /// rows name (`ICON_FIRST` on).
    pub fn images(&self, side: u32) -> Vec<zydra_proto::scene::Image> {
        let side = side.min(u32::from(zydra_proto::scene::MAX_IMAGE_SIDE));
        self.gui_matches()
            .iter()
            .enumerate()
            .filter_map(|(index, app)| {
                let icon = super::icons::icon(&app.icon, side)?;
                Some(zydra_proto::scene::Image { id: ICON_FIRST + index as u32, width: icon.side as u16, height: icon.side as u16, rgba: icon.rgba })
            })
            .collect()
    }

    fn entries(&self) -> Vec<ModelEntry> {
        self.entries_with(0)
    }

    /// The rows; with `icon_side` the Apps rows take their icons at that
    /// size where one is found (0: none looked up).
    fn entries_with(&self, icon_side: u32) -> Vec<ModelEntry> {
        let query = self.query.trim();
        let label = self.browser.as_ref().map_or("needs a browser", |browser| browser.label.as_str());
        if self.tagged {
            let mut entries = Vec::new();
            if query.is_empty() {
                entries.push(list::item(START, browser::display(browser::START_PAGE), "start page", Symbol::GLOBE, &[]));
            }
            if let Some(url) = browser::address(query) {
                entries.push(list::item(OPEN_ADDRESS, browser::display(&url), browser::host(&url), Symbol::GLOBE, &[]));
            }
            if !query.is_empty() {
                entries.push(list::item(SEARCH, query, "google", Symbol::SEARCH, &[]));
            }
            return entries;
        }
        let mut entries = vec![list::item(TERMINAL, "Terminal", "a new shell", Symbol::APPS, &[])];
        for (action, row, note) in self.rows() {
            if self.row_matches(action, row, &note) {
                let icon = match action {
                    BROWSER => Symbol::GLOBE,
                    GUI_PREVIEW => Symbol::APPS,
                    _ => Symbol(0),
                };
                entries.push(list::item(action, row, &note, icon, &[]));
            }
        }
        if let Some(url) = browser::address(query) {
            entries.push(list::heading("Web"));
            entries.push(list::item(OPEN_ADDRESS, browser::display(&url), label, Symbol::GLOBE, &[]));
        }
        let gui = self.gui_matches();
        if !gui.is_empty() {
            entries.push(list::heading("Apps"));
        }
        for (index, app) in gui.into_iter().enumerate() {
            let icon = icon_side > 0 && super::icons::icon(&app.icon, icon_side.min(u32::from(zydra_proto::scene::MAX_IMAGE_SIDE))).is_some();
            let mut entry = list::item(GUI_FIRST + index as u32, &app.name, &app.note, if icon { Symbol(0) } else { Symbol::APPS }, &[]);
            if icon {
                entry.image = ICON_FIRST + index as u32;
            }
            entries.push(entry);
        }
        let matches = self.matches();
        if !matches.is_empty() {
            entries.push(list::heading("Commands"));
        }
        for (index, command) in matches.into_iter().enumerate() {
            entries.push(list::item(COMMANDS_FIRST + index as u32, command, "", Symbol(0), &[]));
        }
        entries
    }

    pub fn model(&self, view: &View, settings: &Settings) -> PanelModel {
        self.surface(view, settings).model.unwrap_or_default()
    }

    pub fn surface(&self, view: &View, settings: &Settings) -> Surface {
        let _ = settings;
        let entries = self.entries_with(icon_side(view.screen));
        let hints = list::nav_hints("close");
        let label = self.browser.as_ref().map_or("", |browser| browser.label.as_str());
        let chips = [("browser", true), (label, false)];
        let lowered = self.query.trim_start().to_ascii_lowercase();
        let scheme = lowered.starts_with("https://") || lowered.starts_with("http://");
        let page = ListPage {
            query: Some(&self.query),
            prefix: (self.tagged && !scheme).then_some("https://"),
            chips: if self.tagged { &chips } else { &[] },
            ..ListPage::new(LAUNCHER_PANEL, PanelKind::LAUNCHER, "", &entries, Some(self.selected), &hints)
        };
        list::surface(&page, view.screen, &view.theme, view.boxy)
    }
}

/// The Apps rows' icon size in pixels: square in the two cells of a row
/// a symbol takes; 0 while the cell size is not known.
pub fn icon_side(screen: zydra_proto::Screen) -> u32 {
    u32::from(screen.cell_height).min(2 * u32::from(screen.cell_width))
}

/// Every executable name on PATH, sorted, once each.
fn path_commands() -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let mut names = BTreeSet::new();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let executable = entry.metadata().is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0);
            if executable && let Ok(name) = entry.file_name().into_string() {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_layout::cosmoja::LayoutMode;
    use zydra_proto::Screen;

    fn key(name: &str, text: &str) -> Key {
        Key { key: name.into(), code: String::new(), mods: 0, text: text.into(), action: KeyAction::Press }
    }

    fn view() -> View<'static> {
        View { rows: &[], active_row: 0, layout: LayoutMode::Tiling, screen: Screen { cols: 150, rows: 30, cell_width: 10, cell_height: 20 }, theme: zydra_desktop_paint::palette::Colors::DEFAULT, now_unix: 0, boxy: false }
    }

    fn carbonyl() -> Option<Browser> {
        Browser::find(&Settings { browser: "carbonyl".into(), ..Settings::default() }.browser)
    }

    fn shown(launcher: &Launcher) -> String {
        list::text(&launcher.surface(&view(), &Settings::default()).panel).join("\n")
    }

    fn typed(launcher: &mut Launcher, text: &str) {
        let (view, mut settings) = (view(), Settings::default());
        for letter in text.chars() {
            let letter = letter.to_string();
            assert_eq!(launcher.key(&key(&letter, &letter), &view, &mut settings), Outcome::Redraw);
        }
    }

    #[test]
    fn terminal_comes_first_and_enter_opens_it() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(None, Vec::new());
        let surface = launcher.surface(&view, &settings);
        assert_eq!((surface.panel.id, surface.panel.kind), (LAUNCHER_PANEL, PanelKind::LAUNCHER));
        assert!(list::text(&surface.panel).iter().any(|row| row.contains("Terminal")));
        assert_eq!(surface.panel.selected, Some(TERMINAL));
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::OpenTerminal));
        assert_eq!(launcher.action(TERMINAL), Outcome::Act(Action::OpenTerminal));
        assert_eq!(launcher.key(&key("Escape", ""), &view, &mut settings), Outcome::Closed);
    }

    #[test]
    fn typing_finds_path_commands_and_enter_runs_one() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(None, Vec::new());
        launcher.commands = Some(vec!["htop".into(), "python3".into(), "sh".into(), "tophat".into()]);
        typed(&mut launcher, "top");
        let text = shown(&launcher);
        assert!(text.contains("/  top") && text.contains("tophat") && text.contains("htop") && !text.contains("python3"), "{text}");
        // Names that start with the query come first.
        assert!(text.find("tophat") < text.find("htop"), "{text}");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("tophat".into())));
        assert_eq!(launcher.key(&key("ArrowDown", ""), &view, &mut settings), Outcome::Redraw);
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("htop".into())));
        assert_eq!(launcher.key(&key("Backspace", ""), &view, &mut settings), Outcome::Redraw);
        assert_eq!(launcher.query, "to");
        assert_eq!(launcher.action(COMMANDS_FIRST + 50), Outcome::Ignored);
        assert!(!path_commands().is_empty(), "PATH has commands");
    }

    /// GUI apps by capture: the desktop entries whose name or note a word
    /// of the query starts show under Apps, and Enter opens one in a tile.
    #[test]
    fn typing_finds_gui_apps_under_apps_and_enter_opens_one() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(None, Vec::new());
        launcher.commands = Some(vec!["firefox".into()]);
        let app = |name: &str, note: &str, command: &str| DesktopApp { name: name.into(), note: note.into(), command: command.into(), icon: String::new() };
        launcher.gui = Some(vec![app("Firefox", "Web Browser", "firefox --name firefox"), app("GIMP", "Image Editor", "gimp-2.10")]);
        typed(&mut launcher, "fire");
        let text = shown(&launcher);
        assert!(text.contains("Apps") && text.contains("Firefox") && !text.contains("GIMP"), "{text}");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::OpenApp("Firefox".into(), "firefox --name firefox".into())));
        launcher.query.clear();
        typed(&mut launcher, "image");
        assert_eq!(launcher.action(GUI_FIRST), Outcome::Act(Action::OpenApp("GIMP".into(), "gimp-2.10".into())), "by its note");
        assert_eq!(launcher.action(GUI_FIRST + 1), Outcome::Ignored);
        // "Capture a window" only where the portal can work.
        launcher.query.clear();
        typed(&mut launcher, "capture");
        assert!(!shown(&launcher).contains("Capture a window"));
        launcher.share = true;
        launcher.query.clear();
        typed(&mut launcher, "capture");
        assert!(shown(&launcher).contains("Capture a window"));
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::CaptureWindow));
    }

    /// Apps show with nothing typed (the owner: "dont show up by default in
    /// alt+p, only when you search"), the most used first, then the latest.
    #[test]
    fn apps_show_before_anything_is_typed_the_most_used_first() {
        let mut launcher = Launcher::with(None, Vec::new());
        let app = |name: &str| DesktopApp { name: name.into(), note: String::new(), command: name.to_lowercase(), icon: String::new() };
        launcher.gui = Some(vec![app("Calculator"), app("Emacs"), app("Firefox"), app("GIMP")]);
        launcher.used = BTreeMap::from([("GIMP".to_owned(), AppUse { count: 1, last: 50 }), ("Firefox".to_owned(), AppUse { count: 3, last: 10 }), ("Emacs".to_owned(), AppUse { count: 1, last: 90 })]);
        let text = shown(&launcher);
        let order: Vec<usize> = ["Apps", "Firefox", "Emacs", "GIMP", "Calculator"].iter().map(|name| text.find(name).unwrap_or_else(|| panic!("{name}: {text}"))).collect();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
        assert_eq!(launcher.action(GUI_FIRST), Outcome::Act(Action::OpenApp("Firefox".into(), "firefox".into())));
    }

    /// With GUI apps by capture off, one "GUI apps (preview)" row says so;
    /// typing an app's name or "capture" finds it, and Enter opens its card.
    #[test]
    fn gui_apps_off_shows_the_preview_row_that_opens_its_card() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(None, Vec::new());
        assert!(!shown(&launcher).contains("GUI apps (preview)"), "not where apps work");
        launcher.preview = Some("turned off");
        assert!(shown(&launcher).contains("GUI apps (preview)"));
        launcher.commands = Some(Vec::new());
        for query in ["firefox", "capture", "gui"] {
            launcher.query.clear();
            typed(&mut launcher, query);
            assert!(shown(&launcher).contains("GUI apps (preview)"), "{query}");
        }
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::GuiHelp));
    }

    /// The guest's Web browser row: second, under Terminal, naming the
    /// browser; it puts on the `browser` tag, and the field becomes an
    /// address bar whose rows open the address or search Google in it.
    #[test]
    fn web_browser_tags_the_field_and_opens_addresses_and_searches() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(carbonyl(), Vec::new());
        let text = shown(&launcher);
        let lines: Vec<&str> = text.lines().filter(|line| line.contains("Terminal") || line.contains("Web browser")).collect();
        assert!(lines.len() == 2 && lines[0].contains("Terminal") && lines[1].contains("Web browser") && lines[1].contains("Carbonyl"), "{text}");
        assert_eq!(launcher.key(&key("ArrowDown", ""), &view, &mut settings), Outcome::Redraw);
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Redraw);
        assert!(launcher.tagged);
        let surface = launcher.surface(&view, &settings);
        let rows = list::text(&surface.panel);
        assert!(rows[0].contains("https://") && !rows[0].contains("Type an app"), "{rows:?}");
        assert!(rows[1].contains("[browser]") && rows[1].contains("Carbonyl"), "the tag on the rule: {rows:?}");
        assert!(rows.iter().any(|row| row.contains("https://www.google.com") && row.contains("start page")), "{rows:?}");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("carbonyl https://www.google.com/".into())));
        typed(&mut launcher, "rust lang");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("carbonyl 'https://www.google.com/search?q=rust+lang'".into())));
        for _ in 0.."rust lang".len() {
            launcher.key(&key("Backspace", ""), &view, &mut settings);
        }
        typed(&mut launcher, "zydra.sh");
        let text = shown(&launcher);
        assert!(text.contains("https://zydra.sh") && text.contains("google"), "{text}");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("carbonyl https://zydra.sh/".into())));
        assert_eq!(launcher.key(&key("ArrowDown", ""), &view, &mut settings), Outcome::Redraw);
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("carbonyl 'https://www.google.com/search?q=zydra.sh'".into())));
        // Backspace in the empty field takes the tag off.
        for _ in 0.."zydra.sh".len() + 1 {
            assert_eq!(launcher.key(&key("Backspace", ""), &view, &mut settings), Outcome::Redraw);
        }
        assert!(!launcher.tagged && launcher.selected == BROWSER);
        assert!(shown(&launcher).contains("Terminal"));
    }

    /// With no browser the row still shows, and opens the card that says
    /// how to add one; so does an address typed in the field.
    #[test]
    fn with_no_browser_the_row_opens_the_card() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(None, Vec::new());
        assert!(shown(&launcher).contains("Web browser \u{00B7} add one"), "{}", shown(&launcher));
        assert_eq!(launcher.action(BROWSER), Outcome::Act(Action::BrowserHelp));
        assert!(!launcher.tagged);
        launcher.commands = Some(Vec::new());
        typed(&mut launcher, "example.org");
        let text = shown(&launcher);
        assert!(text.contains("https://example.org") && text.contains("needs a browser"), "{text}");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::BrowserHelp));
    }

    /// An address typed in the plain field is selected first and opens in
    /// the browser, as the guest's "Type an app or a URL".
    #[test]
    fn an_address_in_the_field_opens_in_the_browser() {
        let (view, mut settings) = (view(), Settings::default());
        let mut launcher = Launcher::with(carbonyl(), Vec::new());
        launcher.commands = Some(vec!["docs".into()]);
        typed(&mut launcher, "docs.rs");
        assert_eq!(launcher.selected, OPEN_ADDRESS);
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("carbonyl https://docs.rs/".into())));
    }

    /// The guest's app rows that have a terminal app here show under Web
    /// browser with the program as their note; typing a row's name picks it.
    #[test]
    fn terminal_apps_stand_in_for_the_guests_app_rows() {
        let (view, mut settings) = (view(), Settings::default());
        let apps = vec![App { label: "Code", program: "nvim".into() }, App { label: "System monitor", program: "btop".into() }];
        let mut launcher = Launcher::with(carbonyl(), apps);
        let text = shown(&launcher);
        assert!(text.contains("Code \u{00B7} nvim") && text.contains("System monitor \u{00B7} btop"), "{text}");
        assert!(text.find("Web browser") < text.find("Code"), "{text}");
        launcher.commands = Some(vec!["code-server".into(), "sysctl".into()]);
        typed(&mut launcher, "sys");
        assert_eq!(launcher.key(&key("Enter", ""), &view, &mut settings), Outcome::Act(Action::Run("btop".into())));
        let text = shown(&launcher);
        assert!(!text.contains("Code \u{00B7}") && !text.contains("Web browser"), "rows filter: {text}");
        let mut launcher = Launcher::with(carbonyl(), Vec::new());
        launcher.commands = Some(Vec::new());
        typed(&mut launcher, "web");
        assert_eq!(launcher.selected, BROWSER);
    }
}
