// SPDX-License-Identifier: AGPL-3.0-only
//! `config.toml`: the local desktop's settings, in the client's config
//! directory ([`Dirs`]): `~/.config/zydra/config.toml` on Linux and the
//! BSDs (`$XDG_CONFIG_HOME/zydra`), `~/Library/Application
//! Support/sh.zydra.zydra/config.toml` on macOS.
//!
//! The file has two editors: the user, in a text editor, and the menu's
//! Settings and Keys pages, which the local server saves here. So:
//! - The first [`load`] writes [`template`]: every setting commented out at
//!   its default, with what it does. A desktop that had
//!   `local-settings.json` (earlier versions) finds its values in the new
//!   file, its launcher counts in `launcher-use.json`, and the old file
//!   gone.
//! - [`save`] writes only the settings the session changed, into the file
//!   as it is on disk at that moment: a key already there keeps its place
//!   and comments, a key still commented out as the template wrote it is
//!   uncommented where it stands, and every other byte stays. A file that
//!   does not parse is never written over.
//! - A key zydra does not know, or a value it cannot use, is a warning
//!   ([`Loaded::warnings`]) and that setting keeps its default; the other
//!   settings still apply. Only `telemetry` is off then: the value, or the
//!   file that does not parse, may have meant off.
//!
//! The local server reads the file when it starts and again whenever a
//! terminal attaches: a setting changed in the file since the server last
//! read or wrote it wins over the session's (`mux::server`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value};
use zydra_layout::cosmoja::LayoutMode;
use zydra_proto::common::Rgb;
use zydra_proto::control::TerminalColors;
use zydra_proto::cosmoja::{Glass, WallpaperChoice};
use zydra_term_input::chord::{self, KeyChord};
use zydra_term_input::keymap::{Command, Keymap, bindable};

use crate::config::Dirs;

/// The settings file's name in the config directory.
pub const FILE: &str = "config.toml";
/// What earlier versions kept instead, as JSON.
const LEGACY_FILE: &str = "local-settings.json";
/// How often and when the launcher opened each app (JSON).
const APP_USE_FILE: &str = "launcher-use.json";

/// The built-in wallpapers in the guest's order (its wallpaper package's
/// `index.json`): id and title. The client carries the pictures
/// (`wallpaper.rs`).
pub const WALLPAPERS: [(&str, &str); 6] =
    [("jacaranda", "Jacaranda"), ("lavender", "Lavender"), ("dunes", "Dunes"), ("grid", "Grid"), ("dusk", "Dusk"), ("contours", "Contours")];
/// `Settings::wallpaper` for the theme's plain background (the guest's
/// `NO_WALLPAPER`).
pub const NO_WALLPAPER: &str = "none";
/// The default wallpaper with Zydra colours: brown contour lines with
/// purple ones among them, the palette's own colours.
pub const BRAND_WALLPAPER: &str = "contours";

/// ZPKM's Emacs views' launcher (zpkm-emacs).
pub const ZPKM_VIEWS: &str = "zydra-emacs-view";

/// Whether ZPKM is installed here: its views' launcher is an executable on
/// PATH. The one rule for ZPKM's defaults (Zydra colours, the first
/// screen) and its launcher rows; plain Zydra, the same binary without
/// zpkm-emacs, has none of them.
pub fn zpkm_installed() -> bool {
    std::env::var_os("PATH").is_some_and(|path| zpkm_on(&path))
}

/// [`zpkm_installed`] with `path` as PATH.
fn zpkm_on(path: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path).any(|dir| executable(&dir.join(ZPKM_VIEWS)))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}
/// History lines a terminal window keeps by default, as the guest keeps.
pub const DEFAULT_SCROLLBACK: usize = 10_000;
/// The most `scrollback` takes (alacritty's own limit).
pub const MAX_SCROLLBACK: usize = 100_000;

/// The local desktop's settings, as `config.toml` holds them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub layout: LayoutMode,
    /// Boxy, Tiling's option: square tiles edge to edge, one thin line
    /// between neighbours, no gaps or margins.
    pub boxy: bool,
    /// Cosmoja v2, the pane prototype (ZPKM v2 spec 8.3): the local desktop
    /// opens in the client's pane view with a menu bar and docks.
    pub cosmoja_v2: bool,
    /// A built-in wallpaper's id, `none`, or empty for the default (the
    /// guest's `CosmojaLayout::wallpaper`).
    pub wallpaper: String,
    /// Frosted glass, under Transparency (`frosted`).
    pub glass: bool,
    /// How much of the wallpaper shows through the bars and title bars, in
    /// percent; 0 is solid (Transparency off).
    pub transparency: u8,
    pub reduced_motion: bool,
    /// Command name to chord texts, only the commands whose keys differ
    /// from the defaults (`Keymap::overrides`).
    pub keys: BTreeMap<String, Vec<String>>,
    /// "Restore my windows after a restart": the server saves the session
    /// (`mux::persist`) and reopens it at its next start. Off keeps nothing.
    pub restore: bool,
    /// "Reopen my commands": known agents resume and launcher commands run
    /// again after a restart (else their windows come back as shells in
    /// their folders). On by default, as the guest's "Resume agents after a
    /// restart" is for new workspaces; a `local-settings.json` written
    /// before keeps the value it was written with.
    pub resume_commands: bool,
    /// "Keep terminal text": each terminal's last lines come back above its
    /// new shell (`persist::TEXT_LINES`). Off by default: the text can hold
    /// what was on screen, secrets too.
    pub keep_text: bool,
    /// Commands pinned to Cosmoja's dock, left to right.
    pub pinned: Vec<String>,
    /// The launcher's web browser as a command line, `{url}` where the
    /// address goes (else it goes last); empty picks the first known
    /// terminal browser on PATH (`browser::Browser::find`).
    pub browser: String,
    /// "GUI apps in tiles (preview)": GUI apps open in tiles by capture
    /// (`mux/capture`), as `ZYDRA_GUI=capture` turns them on.
    pub gui_apps: bool,
    /// History lines each terminal window keeps.
    pub scrollback: usize,
    /// The daily look for a newer version (`update::spawn_nudge`).
    pub update_check: bool,
    /// The daily usage report (`crate::telemetry`).
    pub telemetry: bool,
    /// The harness new agent sessions use: claude or codex (ZPKM).
    pub agent: String,
    /// The side chat's width in columns (Alt+Shift+S), as last dragged.
    pub side_width: u16,
    /// A push into the top-left corner opens the side chat over the
    /// windows (owner, 2026-12-21). On by default.
    pub hot_corner: bool,
    /// Alt+Shift+S opens the side chat over the windows instead of beside
    /// them. Off by default: it makes room, as before.
    pub side_chat_overlay: bool,
    /// "Zydra colours": the desktop draws in Zydra's coffee palette
    /// (`zydra_desktop_paint::brand`) and tells its programs the brand's
    /// terminal colours, instead of the attached terminal's. On by
    /// default where ZPKM is installed (owner, 2026-12-22), off for plain
    /// Zydra; `[theme]` still goes over either.
    pub zydra_colors: bool,
    /// What a desktop with nothing to restore opens (`Start`).
    pub start: Start,
    /// Colours of the user's own over the attached terminal's.
    pub theme: Theme,
}

impl Default for Settings {
    /// [`Settings::defaults`] for this machine: ZPKM's where it is installed.
    fn default() -> Self {
        Self::defaults(zpkm_installed())
    }
}

impl Settings {
    /// As a new guest workspace (`CosmojaLayout::fresh`): frosted glass,
    /// the default wallpaper, Tiling. With `zpkm` (ZPKM installed) Zydra
    /// colours are on; plain Zydra keeps the terminal's colours, as it
    /// always did (Main, 2026-12-22).
    pub fn defaults(zpkm: bool) -> Self {
        Self {
            layout: LayoutMode::Tiling,
            boxy: false,
            cosmoja_v2: false,
            wallpaper: String::new(),
            glass: true,
            transparency: Self::TRANSPARENT,
            reduced_motion: false,
            keys: BTreeMap::new(),
            restore: true,
            resume_commands: true,
            keep_text: false,
            pinned: Vec::new(),
            browser: String::new(),
            gui_apps: false,
            scrollback: DEFAULT_SCROLLBACK,
            update_check: true,
            telemetry: true,
            agent: "claude".into(),
            side_width: zydra_agent_ui::side::DEFAULT_WIDTH,
            hot_corner: true,
            side_chat_overlay: false,
            zydra_colors: zpkm,
            start: Start::Zpkm,
            theme: Theme::default(),
        }
    }
}

/// What a desktop with nothing to restore opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Start {
    /// ZPKM's first screen where ZPKM is installed: the agent chat docked
    /// on the left, Calendar above Brain on the right (owner, 2026-12-22).
    /// Plain Zydra opens a shell.
    #[default]
    Zpkm,
    /// One terminal.
    Shell,
}

impl Start {
    pub fn name(self) -> &'static str {
        match self {
            Self::Zpkm => "zpkm",
            Self::Shell => "shell",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Zpkm, Self::Shell].into_iter().find(|start| start.name() == name)
    }

    /// This desktop's: `ZYDRA_START` when it names one, else `self`.
    pub fn or_env(self) -> Self {
        std::env::var("ZYDRA_START").ok().and_then(|name| Self::from_name(&name)).unwrap_or(self)
    }
}

/// `[theme]`: colours that replace the attached terminal's. The local
/// desktop draws in its terminal's colours and tells its programs those
/// (OSC 10, 11, 4); a colour set here replaces the terminal's in both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Theme {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    /// The 16 ANSI colours; `None` keeps the terminal's.
    pub palette: [Option<Rgb>; 16],
}

impl Theme {
    /// The terminal's colours with this theme's over them.
    pub fn apply(&self, colors: TerminalColors) -> TerminalColors {
        let mut out = colors;
        if let Some(foreground) = self.foreground {
            out.foreground = foreground;
        }
        if let Some(background) = self.background {
            out.background = background;
        }
        for (slot, colour) in out.palette.iter_mut().zip(self.palette) {
            if let Some(colour) = colour {
                *slot = colour;
            }
        }
        out
    }
}

/// One setting: a top-level key of `config.toml` (`[theme]` and `[keys]`
/// are tables).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Layout,
    Boxy,
    CosmojaV2,
    Wallpaper,
    Transparency,
    Frosted,
    ReducedMotion,
    Restore,
    ResumeCommands,
    KeepText,
    GuiApps,
    Browser,
    Pinned,
    Scrollback,
    UpdateCheck,
    Telemetry,
    Agent,
    SideWidth,
    HotCorner,
    SideChatOverlay,
    ZydraColors,
    Start,
    Theme,
    Keys,
}

impl Field {
    pub const ALL: [Self; 24] = [
        Self::Layout,
        Self::Boxy,
        Self::CosmojaV2,
        Self::Wallpaper,
        Self::Transparency,
        Self::Frosted,
        Self::ReducedMotion,
        Self::Restore,
        Self::ResumeCommands,
        Self::KeepText,
        Self::GuiApps,
        Self::Browser,
        Self::Pinned,
        Self::Scrollback,
        Self::UpdateCheck,
        Self::Telemetry,
        Self::Agent,
        Self::SideWidth,
        Self::HotCorner,
        Self::SideChatOverlay,
        Self::ZydraColors,
        Self::Start,
        Self::Theme,
        Self::Keys,
    ];

    /// Its key in the file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Layout => "layout",
            Self::Boxy => "boxy",
            Self::CosmojaV2 => "cosmoja_v2",
            Self::Wallpaper => "wallpaper",
            Self::Transparency => "transparency",
            Self::Frosted => "frosted",
            Self::ReducedMotion => "reduced_motion",
            Self::Restore => "restore",
            Self::ResumeCommands => "resume_commands",
            Self::KeepText => "keep_text",
            Self::GuiApps => "gui_apps",
            Self::Browser => "browser",
            Self::Pinned => "pinned",
            Self::Scrollback => "scrollback",
            Self::UpdateCheck => "update_check",
            Self::Telemetry => "telemetry",
            Self::Agent => "agent",
            Self::SideWidth => "side_width",
            Self::HotCorner => "hot_corner",
            Self::SideChatOverlay => "side_chat_overlay",
            Self::ZydraColors => "zydra_colors",
            Self::Start => "start",
            Self::Theme => "theme",
            Self::Keys => "keys",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }
}

impl Settings {
    /// What the Transparency switch sets when it turns on.
    pub const TRANSPARENT: u8 = 30;

    /// The settings that differ in `newer`.
    pub fn changed(&self, newer: &Self) -> Vec<Field> {
        Field::ALL.into_iter().filter(|&field| !self.same(newer, field)).collect()
    }

    fn same(&self, other: &Self, field: Field) -> bool {
        match field {
            Field::Layout => self.layout == other.layout,
            Field::Boxy => self.boxy == other.boxy,
            Field::CosmojaV2 => self.cosmoja_v2 == other.cosmoja_v2,
            Field::Wallpaper => self.wallpaper == other.wallpaper,
            Field::Transparency => self.transparency == other.transparency,
            Field::Frosted => self.glass == other.glass,
            Field::ReducedMotion => self.reduced_motion == other.reduced_motion,
            Field::Restore => self.restore == other.restore,
            Field::ResumeCommands => self.resume_commands == other.resume_commands,
            Field::KeepText => self.keep_text == other.keep_text,
            Field::GuiApps => self.gui_apps == other.gui_apps,
            Field::Browser => self.browser == other.browser,
            Field::Pinned => self.pinned == other.pinned,
            Field::Scrollback => self.scrollback == other.scrollback,
            Field::UpdateCheck => self.update_check == other.update_check,
            Field::Telemetry => self.telemetry == other.telemetry,
            Field::Agent => self.agent == other.agent,
            Field::SideWidth => self.side_width == other.side_width,
            Field::HotCorner => self.hot_corner == other.hot_corner,
            Field::SideChatOverlay => self.side_chat_overlay == other.side_chat_overlay,
            Field::ZydraColors => self.zydra_colors == other.zydra_colors,
            Field::Start => self.start == other.start,
            Field::Theme => self.theme == other.theme,
            Field::Keys => self.keys == other.keys,
        }
    }

    /// Takes `field`'s value from `from`.
    pub fn take(&mut self, from: &Self, field: Field) {
        match field {
            Field::Layout => self.layout = from.layout,
            Field::Boxy => self.boxy = from.boxy,
            Field::CosmojaV2 => self.cosmoja_v2 = from.cosmoja_v2,
            Field::Wallpaper => self.wallpaper.clone_from(&from.wallpaper),
            Field::Transparency => self.transparency = from.transparency,
            Field::Frosted => self.glass = from.glass,
            Field::ReducedMotion => self.reduced_motion = from.reduced_motion,
            Field::Restore => self.restore = from.restore,
            Field::ResumeCommands => self.resume_commands = from.resume_commands,
            Field::KeepText => self.keep_text = from.keep_text,
            Field::GuiApps => self.gui_apps = from.gui_apps,
            Field::Browser => self.browser.clone_from(&from.browser),
            Field::Pinned => self.pinned.clone_from(&from.pinned),
            Field::Scrollback => self.scrollback = from.scrollback,
            Field::UpdateCheck => self.update_check = from.update_check,
            Field::Telemetry => self.telemetry = from.telemetry,
            Field::Agent => self.agent.clone_from(&from.agent),
            Field::SideWidth => self.side_width = from.side_width,
            Field::HotCorner => self.hot_corner = from.hot_corner,
            Field::SideChatOverlay => self.side_chat_overlay = from.side_chat_overlay,
            Field::ZydraColors => self.zydra_colors = from.zydra_colors,
            Field::Start => self.start = from.start,
            Field::Theme => self.theme = from.theme,
            Field::Keys => self.keys.clone_from(&from.keys),
        }
    }

    /// The glass as the wire says it: Transparency off is solid, on is
    /// clear, on with Frosted is frosted.
    pub fn glass_mode(&self) -> Glass {
        match (self.transparency, self.glass) {
            (0, _) => Glass::Solid,
            (_, false) => Glass::Clear,
            (_, true) => Glass::Frosted,
        }
    }

    /// The wallpaper as the wire names it: the chosen built-in one, by
    /// default the coffee-brown contours with Zydra colours and the
    /// jacaranda photo without, empty for none. An unknown id reads as the
    /// default.
    pub fn wallpaper_id(&self) -> &str {
        match self.wallpaper.as_str() {
            NO_WALLPAPER => "",
            chosen if WALLPAPERS.iter().any(|(id, _)| *id == chosen) => chosen,
            _ if self.zydra_colors => BRAND_WALLPAPER,
            _ => WALLPAPERS[0].0,
        }
    }

    /// Settings' Wallpaper row: the shown wallpaper's title.
    pub fn wallpaper_title(&self) -> &'static str {
        let id = self.wallpaper_id();
        WALLPAPERS.iter().find(|(choice, _)| *choice == id).map_or("None", |(_, title)| title)
    }

    /// A click on the Wallpaper row: the next built-in one, then none,
    /// then round again (the guest's `wallpaper_row`).
    pub fn next_wallpaper(&mut self) {
        let id = self.wallpaper_id();
        let next = match WALLPAPERS.iter().position(|(choice, _)| *choice == id) {
            Some(at) if at + 1 < WALLPAPERS.len() => WALLPAPERS[at + 1].0,
            Some(_) => NO_WALLPAPER,
            None => WALLPAPERS[0].0,
        };
        self.wallpaper = next.to_owned();
    }

    /// The built-in wallpapers as `Layout.wallpapers` lists them.
    pub fn wallpapers() -> Vec<WallpaperChoice> {
        WALLPAPERS.iter().map(|(id, title)| WallpaperChoice { id: (*id).to_owned(), title: (*title).to_owned() }).collect()
    }

    /// `field` as the file writes it.
    fn value(&self, field: Field) -> Option<Value> {
        Some(match field {
            Field::Layout => Value::from(layout_name(self.layout)),
            Field::Boxy => Value::from(self.boxy),
            Field::CosmojaV2 => Value::from(self.cosmoja_v2),
            Field::Wallpaper => Value::from(self.wallpaper.as_str()),
            Field::Transparency => Value::from(i64::from(self.transparency)),
            Field::Frosted => Value::from(self.glass),
            Field::ReducedMotion => Value::from(self.reduced_motion),
            Field::Restore => Value::from(self.restore),
            Field::ResumeCommands => Value::from(self.resume_commands),
            Field::KeepText => Value::from(self.keep_text),
            Field::GuiApps => Value::from(self.gui_apps),
            Field::Browser => Value::from(self.browser.as_str()),
            Field::Pinned => Value::Array(self.pinned.iter().map(String::as_str).collect()),
            Field::Scrollback => Value::from(self.scrollback as i64),
            Field::UpdateCheck => Value::from(self.update_check),
            Field::Telemetry => Value::from(self.telemetry),
            Field::Agent => Value::from(self.agent.as_str()),
            Field::SideWidth => Value::from(i64::from(self.side_width)),
            Field::HotCorner => Value::from(self.hot_corner),
            Field::SideChatOverlay => Value::from(self.side_chat_overlay),
            Field::ZydraColors => Value::from(self.zydra_colors),
            Field::Start => Value::from(self.start.name()),
            Field::Theme | Field::Keys => return None,
        })
    }
}

fn layout_name(layout: LayoutMode) -> &'static str {
    match layout {
        LayoutMode::Tiling => "tiling",
        LayoutMode::Cosmoja => "cosmoja",
    }
}

/// `config.toml` in the client's config directory, if there is a home.
pub fn path() -> Option<PathBuf> {
    Some(Dirs::locate()?.config.join(FILE))
}

/// What [`load`] or [`parse`] read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    pub settings: Settings,
    /// One line per key skipped, `line N: ...`.
    pub warnings: Vec<String>,
    /// The file could not be read or parsed: `settings` are the defaults,
    /// not the file's.
    pub broken: bool,
}

// --- Reading -----------------------------------------------------------

/// The settings in `path`. A missing file is the first run: the template
/// goes there (with `local-settings.json`'s values, if the desktop had
/// one) and the defaults apply. A file that cannot be read or parsed gives
/// the defaults, `broken`, and a warning that says where.
pub fn load(path: &Path) -> Loaded {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text).unwrap_or_else(|error| broken(format!("{error}; every setting is at its default, and changes made in the menu are not saved until it is fixed"))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => first_run(path),
        Err(error) => broken(format!("cannot read it: {error}")),
    }
}

/// The defaults, but no usage report: the file may have turned it off.
fn broken(warning: String) -> Loaded {
    Loaded { settings: Settings { telemetry: false, ..Settings::default() }, warnings: vec![warning], broken: true }
}

/// Whether `path` (`config.toml`) leaves the daily usage report on: a
/// missing file does, one that cannot be read or parsed does not. Unlike
/// [`load`] it never writes the first run's file, so a launch can ask
/// without waiting for the disk.
pub fn telemetry(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text).is_ok_and(|loaded| loaded.settings.telemetry),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// `text` as settings, a warning per key skipped. Err: it is not TOML.
pub fn parse(text: &str) -> Result<Loaded, String> {
    let document = toml_edit::Document::parse(text).map_err(|error| syntax_error(text, &error))?;
    let mut reader = Reader { text, warnings: Vec::new() };
    let mut settings = Settings::default();
    let root = document.as_table();
    for (name, item) in root.iter() {
        // The client's sources (`crate::sources`), not a desktop setting.
        if name == crate::sources::CONFIG_KEY {
            continue;
        }
        let at = root.get_key_value(name).and_then(|(key, _)| key.span());
        match Field::from_name(name) {
            Some(field) => reader.field(&mut settings, field, item, at),
            None => reader.warn(at, format!("{name} is not a setting; ignored")),
        }
    }
    reader.telemetry_under_a_table(&mut settings, root);
    Ok(Loaded { settings, warnings: reader.warnings, broken: false })
}

fn syntax_error(text: &str, error: &toml_edit::TomlError) -> String {
    format!("line {}: not valid TOML: {}", line_of(text, error.span()), error.message().trim())
}

/// The 1-based line `span` starts on.
fn line_of(text: &str, span: Option<Range<usize>>) -> usize {
    let start = span.map_or(0, |span| span.start.min(text.len()));
    text[..start].matches('\n').count() + 1
}

struct Reader<'a> {
    text: &'a str,
    warnings: Vec<String>,
}

impl Reader<'_> {
    fn warn(&mut self, at: Option<Range<usize>>, message: String) {
        self.warnings.push(format!("line {}: {message}", line_of(self.text, at)));
    }

    /// An item's text as the file has it.
    fn shown(&self, item: &Item) -> String {
        item.span().and_then(|span| self.text.get(span)).map_or_else(|| item.type_name().to_owned(), |text| text.trim().to_owned())
    }

    fn shown_value(&self, value: &Value) -> String {
        value.span().and_then(|span| self.text.get(span)).map_or_else(|| value.type_name().to_owned(), |text| text.trim().to_owned())
    }

    fn field(&mut self, settings: &mut Settings, field: Field, item: &Item, at: Option<Range<usize>>) {
        let shown = self.shown(item);
        let result = match field {
            Field::Layout => match item.as_str() {
                Some("tiling") => Ok(LayoutMode::Tiling),
                Some("cosmoja") => Ok(LayoutMode::Cosmoja),
                _ => Err(format!("{shown} is not \"tiling\" or \"cosmoja\"")),
            }
            .map(|layout| settings.layout = layout),
            Field::Wallpaper => item
                .as_str()
                .filter(|id| id.is_empty() || *id == NO_WALLPAPER || WALLPAPERS.iter().any(|(choice, _)| choice == id))
                .map(|id| settings.wallpaper = id.to_owned())
                .ok_or_else(|| format!("{shown} is not one of {}, or \"none\"", WALLPAPERS.iter().map(|(id, _)| format!("\"{id}\"")).collect::<Vec<_>>().join(", "))),
            Field::Transparency => whole(item, 100).map(|value| settings.transparency = value as u8).map_err(|()| format!("{shown} is not a whole number from 0 to 100")),
            Field::Boxy => boolean(item, &shown).map(|value| settings.boxy = value),
            Field::CosmojaV2 => boolean(item, &shown).map(|value| settings.cosmoja_v2 = value),
            Field::Frosted => boolean(item, &shown).map(|value| settings.glass = value),
            Field::ReducedMotion => boolean(item, &shown).map(|value| settings.reduced_motion = value),
            Field::Restore => boolean(item, &shown).map(|value| settings.restore = value),
            Field::ResumeCommands => boolean(item, &shown).map(|value| settings.resume_commands = value),
            Field::KeepText => boolean(item, &shown).map(|value| settings.keep_text = value),
            Field::GuiApps => boolean(item, &shown).map(|value| settings.gui_apps = value),
            Field::UpdateCheck => boolean(item, &shown).map(|value| settings.update_check = value),
            // A value that may have meant off is off.
            Field::Telemetry => {
                settings.telemetry = item.as_bool().unwrap_or(false);
                if item.as_bool().is_none() {
                    self.warn(at.clone(), format!("telemetry: {shown} is not true or false; no usage report is sent"));
                }
                Ok(())
            }
            Field::Agent => match item.as_str() {
                Some(harness @ ("claude" | "codex")) => {
                    settings.agent = harness.to_owned();
                    Ok(())
                }
                _ => Err(format!("{shown} is not \"claude\" or \"codex\"")),
            },
            Field::SideWidth => whole(item, i64::from(u16::MAX)).map(|value| settings.side_width = value as u16).map_err(|()| format!("{shown} is not a whole number of columns")),
            Field::HotCorner => boolean(item, &shown).map(|value| settings.hot_corner = value),
            Field::SideChatOverlay => boolean(item, &shown).map(|value| settings.side_chat_overlay = value),
            Field::ZydraColors => boolean(item, &shown).map(|value| settings.zydra_colors = value),
            Field::Start => item.as_str().and_then(Start::from_name).map(|start| settings.start = start).ok_or_else(|| format!("{shown} is not \"zpkm\" or \"shell\"")),
            Field::Browser => item.as_str().map(|value| settings.browser = value.to_owned()).ok_or_else(|| format!("{shown} is not a string")),
            Field::Pinned => strings(item).map(|value| settings.pinned = value).ok_or_else(|| format!("{shown} is not a list of strings")),
            Field::Scrollback => {
                whole(item, MAX_SCROLLBACK as i64).map(|value| settings.scrollback = value as usize).map_err(|()| format!("{shown} is not a whole number from 0 to {MAX_SCROLLBACK}"))
            }
            Field::Theme => {
                self.theme(settings, item, at.clone());
                Ok(())
            }
            Field::Keys => {
                self.keys(settings, item, at.clone());
                Ok(())
            }
        };
        if let Err(why) = result {
            self.warn(at, format!("{}: {why}; the default instead", field.name()));
        }
    }

    /// `telemetry = false` added at the end of the file lands under its last
    /// table, `[keys]` in the file the first run writes. TOML calls it a key
    /// of that table, but whoever wrote it turned the usage report off.
    fn telemetry_under_a_table(&mut self, settings: &mut Settings, root: &Table) {
        let name = Field::Telemetry.name();
        for (table, item) in root.iter() {
            let tables = item.as_table_like().into_iter().chain(item.as_array_of_tables().into_iter().flatten().map(|table| table as &dyn TableLike));
            for (key, value) in tables.filter_map(|table| table.get_key_value(name)) {
                let on = value.as_bool() == Some(true);
                settings.telemetry &= on;
                let effect = if on { "ignored there" } else { "no usage report is sent" };
                self.warn(key.span(), format!("{name} belongs above the first table, not under {table}; {effect}"));
            }
        }
    }

    fn theme(&mut self, settings: &mut Settings, item: &Item, at: Option<Range<usize>>) {
        let Some(table) = item.as_table_like() else {
            return self.warn(at, "theme: not a table such as [theme]; the terminal's colours instead".into());
        };
        let mut theme = Theme::default();
        for (name, value) in table.iter() {
            let at = table.get_key_value(name).and_then(|(key, _)| key.span());
            let shown = self.shown(value);
            match name {
                "foreground" | "background" => match value.as_str().and_then(parse_colour) {
                    Some(colour) if name == "foreground" => theme.foreground = Some(colour),
                    Some(colour) => theme.background = Some(colour),
                    None => self.warn(at, format!("theme.{name}: {shown} is not a colour such as \"#1e1e2e\"; the terminal's instead")),
                },
                "palette" => match value.as_array().filter(|array| array.len() <= 16) {
                    Some(array) => {
                        for (index, entry) in array.iter().enumerate() {
                            match entry.as_str() {
                                Some("") => {}
                                Some(text) if parse_colour(text).is_some() => theme.palette[index] = parse_colour(text),
                                _ => self.warn(at.clone(), format!("theme.palette: entry {} is not a colour such as \"#1e1e2e\" or \"\"; the terminal's instead", index + 1)),
                            }
                        }
                    }
                    None => self.warn(at, format!("theme.palette: {shown} is not a list of at most 16 colours; the terminal's instead")),
                },
                // `telemetry_under_a_table` says it.
                "telemetry" => {}
                other => self.warn(at, format!("theme.{other} is not a setting; ignored")),
            }
        }
        settings.theme = theme;
    }

    fn keys(&mut self, settings: &mut Settings, item: &Item, at: Option<Range<usize>>) {
        let Some(table) = item.as_table_like() else {
            return self.warn(at, "keys: not a table such as [keys]; the default keys instead".into());
        };
        let mut wanted: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut lines: BTreeMap<String, Option<Range<usize>>> = BTreeMap::new();
        for (name, value) in table.iter() {
            let at = table.get_key_value(name).and_then(|(key, _)| key.span());
            if name == Field::Telemetry.name() {
                // `telemetry_under_a_table` says it.
                continue;
            }
            if Command::from_name(name).is_none() {
                self.warn(at, format!("keys: {name} is not a command; ignored"));
                continue;
            }
            let Some(array) = value.as_array() else {
                self.warn(at, format!("keys.{name}: {} is not a list of keys such as [\"alt+h\"]; its default keys instead", self.shown(value)));
                continue;
            };
            let mut chords = Vec::new();
            for entry in array {
                match entry.as_str().and_then(|text| chord::parse(text).filter(|&chord| bindable(chord)).map(|chord| chord.text())) {
                    Some(text) => chords.push(text),
                    None => self.warn(
                        at.clone(),
                        format!("keys.{name}: {} is not a key with Alt, Ctrl or Super, such as \"alt+h\" or \"ctrl+alt+left\"; skipped", self.shown_value(entry)),
                    ),
                }
            }
            lines.insert(name.to_owned(), at);
            wanted.insert(name.to_owned(), chords);
        }
        // A chord two commands name goes to the first in the key list.
        let keymap = Keymap::from_overrides(&wanted);
        for (name, texts) in &wanted {
            let Some(command) = Command::from_name(name) else { continue };
            for text in texts {
                if let Some(chord) = chord::parse(text)
                    && !keymap.chords(command).contains(&chord)
                {
                    let holder = keymap.command(chord).map_or("another command", Command::name);
                    self.warn(lines[name].clone(), format!("keys.{name}: {text} already runs {holder}; skipped"));
                }
            }
        }
        settings.keys = keymap.overrides();
    }
}

fn boolean(item: &Item, shown: &str) -> Result<bool, String> {
    item.as_bool().ok_or_else(|| format!("{shown} is not true or false"))
}

/// A whole number from 0 to `most`.
fn whole(item: &Item, most: i64) -> Result<i64, ()> {
    item.as_integer().filter(|value| (0..=most).contains(value)).ok_or(())
}

fn strings(item: &Item) -> Option<Vec<String>> {
    item.as_array()?.iter().map(|value| value.as_str().map(str::to_owned)).collect()
}

/// `#rrggbb`.
fn parse_colour(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#').filter(|digits| digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

fn colour_text(colour: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", colour[0], colour[1], colour[2])
}

// --- Writing -----------------------------------------------------------

/// Writes `fields` of `settings` into `path` as it is on disk now (the
/// template if there is none), everything else in it kept. Refuses a file
/// that does not parse. A symbolic link is followed, so a file a dotfiles
/// manager links stays where it lives.
pub fn save(path: &Path, settings: &Settings, fields: &[Field]) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => template(),
        Err(error) => return Err(error),
    };
    let updated = write_fields(&text, settings, fields).map_err(|why| io::Error::other(format!("{}: {why}; not saved", target.display())))?;
    if updated == text && target.exists() {
        return Ok(());
    }
    private_dir(&target).write_private(&target, updated.as_bytes())
}

fn private_dir(path: &Path) -> Dirs {
    Dirs { config: path.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf) }
}

/// `text` with `fields` of `settings` written in, the rest byte for byte.
/// Err: `text` is not TOML.
pub fn write_fields(text: &str, settings: &Settings, fields: &[Field]) -> Result<String, String> {
    text.parse::<DocumentMut>().map_err(|error| syntax_error(text, &error))?;
    let mut text = text.to_owned();
    for &field in fields {
        text = match field {
            Field::Keys => write_keys(&text, &settings.keys),
            Field::Theme => write_theme(&text, &settings.theme),
            _ => set(&text, None, field.name(), settings.value(field)),
        };
    }
    Ok(text)
}

/// `text` (valid TOML) with `name` in `table` (None: the top level) set to
/// `value`, or removed for None. A key the file has keeps its place, its
/// comments and the spacing around its value; one the template left
/// commented out is uncommented where it is; any other goes at the end of
/// its table.
fn set(text: &str, table: Option<&str>, name: &str, value: Option<Value>) -> String {
    let Ok(mut document) = text.parse::<DocumentMut>() else { return text.to_owned() };
    let Some(value) = value else {
        if let Some(section) = section_mut(&mut document, table, false) {
            section.remove(name);
        }
        return document.to_string();
    };
    if let Some(item) = section_mut(&mut document, table, false).and_then(|section| section.get_mut(name)) {
        match item.as_value_mut() {
            Some(old) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            None => *item = Item::Value(value),
        }
        return document.to_string();
    }
    if let Some(uncommented) = uncomment(text, table, name, &value) {
        return uncommented;
    }
    if let Some(section) = section_mut(&mut document, table, true) {
        section.insert(name, Item::Value(value));
    }
    document.to_string()
}

fn section_mut<'a>(document: &'a mut DocumentMut, table: Option<&str>, create: bool) -> Option<&'a mut dyn TableLike> {
    let Some(name) = table else { return Some(document.as_table_mut()) };
    if create && !document.contains_key(name) {
        document.insert(name, Item::Table(Table::new()));
    }
    document.get_mut(name)?.as_table_like_mut()
}

/// `text` with the commented-out `# NAME = ...` line in `table` replaced
/// by `NAME = VALUE` (a comment after it stays), if there is one and the
/// result still parses with the key set.
fn uncomment(text: &str, table: Option<&str>, name: &str, value: &Value) -> Option<String> {
    let mut section: Option<&str> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let trimmed = body.trim_start();
        if let Some(header) = trimmed.strip_prefix('[') {
            section = Some(header.split(']').next().unwrap_or_default().trim());
        } else if section == table
            && let Some(rest) = trimmed.strip_prefix('#').map(str::trim_start)
            && rest.strip_prefix(name).is_some_and(|after| after.trim_start().starts_with('='))
        {
            let replaced = format!("{}{name} = {}{}{}{}", &text[..start], value.to_string().trim(), trailing_comment(rest, name), &line[body.len()..], &text[end..]);
            let parsed = replaced.parse::<DocumentMut>().ok();
            if parsed.as_ref().is_some_and(|document| lookup(document, table, name).is_some()) {
                return Some(replaced);
            }
        }
        start = end;
    }
    None
}

/// The comment after a commented-out key's value (`  # Open the menu`).
fn trailing_comment(line: &str, name: &str) -> String {
    let Ok(document) = line.parse::<DocumentMut>() else { return String::new() };
    document.get(name).and_then(Item::as_value).and_then(|value| value.decor().suffix()).and_then(|suffix| suffix.as_str()).map(str::to_owned).unwrap_or_default()
}

fn lookup<'a>(document: &'a DocumentMut, table: Option<&str>, name: &str) -> Option<&'a Item> {
    match table {
        None => document.get(name),
        Some(table) => document.get(table)?.as_table_like()?.get(name),
    }
}

/// `[keys]` as `keys` (the overrides) has it: a command written in the
/// file takes its chords (its defaults if it has no override), an
/// override the file lacks is added; a line that already names the same
/// chords is left as written.
fn write_keys(text: &str, keys: &BTreeMap<String, Vec<String>>) -> String {
    let Ok(document) = text.parse::<DocumentMut>() else { return text.to_owned() };
    let in_file: BTreeMap<String, Option<Vec<KeyChord>>> = document
        .get("keys")
        .and_then(Item::as_table_like)
        .map(|table| {
            table
                .iter()
                .filter(|(name, _)| Command::from_name(name).is_some())
                .map(|(name, value)| (name.to_owned(), value.as_array().and_then(|array| array.iter().map(|entry| entry.as_str().and_then(chord::parse)).collect())))
                .collect()
        })
        .unwrap_or_default();
    let mut text = text.to_owned();
    for command in Command::ALL {
        let name = command.name();
        let wanted: Vec<KeyChord> = match keys.get(name) {
            Some(texts) => texts.iter().filter_map(|text| chord::parse(text)).collect(),
            None => command.defaults(),
        };
        match in_file.get(name) {
            Some(Some(chords)) if *chords == wanted => {}
            None if !keys.contains_key(name) => {}
            _ => text = set(&text, Some("keys"), name, Some(chord_list(&wanted))),
        }
    }
    text
}

fn chord_list(chords: &[KeyChord]) -> Value {
    Value::Array(chords.iter().map(KeyChord::text).collect::<Array>())
}

fn write_theme(text: &str, theme: &Theme) -> String {
    let colour = |colour: Option<Rgb>| colour.map(|colour| Value::from(colour_text(colour)));
    let text = set(text, Some("theme"), "foreground", colour(theme.foreground));
    let text = set(&text, Some("theme"), "background", colour(theme.background));
    let palette = theme.palette.iter().any(Option::is_some).then(|| Value::Array(theme.palette.iter().map(|colour| colour.map(colour_text).unwrap_or_default()).collect()));
    set(&text, Some("theme"), "palette", palette)
}

// --- The template, the first run, --print-config -------------------------

/// What the file says of zydra's own requests.
const TWO_REQUESTS: &str = "\
# zydra makes two requests on its own, each at most once a day: the update check
# (update_check below) and a usage report with no account and no ID (telemetry).
";
/// What 0.2 wrote there.
const NO_ANALYTICS: &str = "\
# Zydra sends no analytics, so there is nothing to turn off for that. The only
# request it makes on its own is the update check (update_check below).
";
const TELEMETRY_HELP: &str = "\
# Once a day, send a small usage report: zydra's version, the system, and for the
# last day you used it, how long and in which terminal. No account, no ID, no
# names. `zydra telemetry status` prints the next one; every one sent is also in
# telemetry.jsonl beside this file. `zydra telemetry off`, DO_NOT_TRACK=1 and
# ZYDRA_NO_TELEMETRY=1 turn it off too.
";

/// A file 0.2 wrote says zydra sends no analytics: those two lines, if they
/// are as it wrote them, become what is true now, with the switch below
/// them. Nothing else in the file changes.
pub fn announce_telemetry(path: &Path) -> io::Result<()> {
    let target = fs::canonicalize(path)?;
    let text = fs::read_to_string(&target)?;
    if !text.contains(NO_ANALYTICS) {
        return Ok(());
    }
    let updated = text.replacen(NO_ANALYTICS, &format!("{TWO_REQUESTS}#\n{TELEMETRY_HELP}# telemetry = true\n"), 1);
    private_dir(&target).write_private(&target, updated.as_bytes())
}

/// The file the first run writes: every setting commented out at its
/// default, with what it does. Not `start`: it does nothing without ZPKM,
/// which the public client does not mention (`public-export.sh` checks).
pub fn template() -> String {
    let defaults = Settings::default();
    let shown = |field: Field| defaults.value(field).map(|value| value.to_string().trim().to_owned()).unwrap_or_default();
    let wallpapers = WALLPAPERS.iter().map(|(id, _)| format!("\"{id}\"")).collect::<Vec<_>>().join(", ");
    let mut text = format!(
        "\
# Zydra's settings for the local desktop on this computer: zydra, zydra -s NAME,
# and the desktop zydra ssh reaches when it runs here.
#
# The menu's Settings and Keys pages (Alt+M) save here too: a change made there
# rewrites its own line and leaves the rest of this file as you wrote it.
# Your edits apply when a terminal attaches (run zydra again, or Detach and come
# back). Remove the # in front of a setting to change it. A setting zydra does
# not know, or a value it cannot use, is reported on the desktop and skipped;
# the rest still apply. zydra --print-config prints every setting in effect.
#
{TWO_REQUESTS}
# The desktops' layout: \"tiling\" (columns that scroll sideways) or \"cosmoja\"
# (floating windows, a top bar and a dock). Switching it on a desktop saves it here.
# layout = {layout}

# Tiling's Boxy tiles: square windows edge to edge with one thin line between
# neighbours, no gaps or margins. The menu and the launcher dock square at the
# right edge, above the status bar.
# boxy = {boxy}

# Cosmoja v2, a prototype: the local desktop opens as adjustable panes with
# tabs, a menu bar along the top and the side chat and Feed as docks, with no
# wallpaper. Boxy above picks square or rounded borders. Alt+Shift+Z switches
# it too.
# cosmoja_v2 = {cosmoja_v2}

# Cosmoja's wallpaper: {wallpapers},
# or \"none\" for the theme's plain background. \"\" is the default, jacaranda.
# wallpaper = {wallpaper}

# How much of the wallpaper shows through the bars and title bars, in percent
# from 0 to 100; 0 makes them solid.
# transparency = {transparency}

# Frosted glass behind bars you can see through.
# frosted = {frosted}

# Fewer animations.
# reduced_motion = {reduced_motion}

# Bring each desktop back after a reboot, a killed server or Quit: its windows,
# layout and folders. false keeps nothing and removes what was saved.
# restore = {restore}

# With restore: coding agents (claude, codex) resume their last session and
# launcher commands run again. false brings their windows back as shells.
# resume_commands = {resume_commands}

# With restore: each terminal's last 1000 lines come back above its new shell.
# The text is saved as plain text next to the session, so it is off by default.
# keep_text = {keep_text}

# GUI apps open in tiles on this desktop. A preview: Linux, with Xvfb.
# gui_apps = {gui_apps}

# The launcher's web browser as a command line, {{url}} where the address goes
# (else it goes last), such as \"carbonyl {{url}}\". \"\" picks the first terminal
# browser it finds on PATH.
# browser = {browser}

# Commands pinned to Cosmoja's dock, left to right, such as [\"htop\", \"lazygit\"].
# pinned = {pinned}

# Lines of history each terminal window keeps, from 0 to {MAX_SCROLLBACK}. Windows opened
# after a change take it; more lines take more memory.
# scrollback = {scrollback}

# Once a day, ask https://zydra.sh/client/latest.json whether a newer zydra is
# out, and say so. ZYDRA_NO_UPDATE_CHECK=1 turns it off too.
# update_check = {update_check}

{TELEMETRY_HELP}# telemetry = {telemetry}

# The agent (Alt+Shift+A, Alt+Shift+S): the harness new sessions use, \"claude\"
# or \"codex\", and the side chat's width in columns.
# agent = {agent}
# side_width = {side_width}

# A push of the pointer into the top-left corner opens the side chat over the
# windows (Esc or a click outside closes it; Alt+Shift+F pins it beside them).
# side_chat_overlay makes Alt+Shift+S open it over the windows too.
# hot_corner = {hot_corner}
# side_chat_overlay = {side_chat_overlay}

# Zydra's colours: the desktop's bars, chat and windows in the coffee palette,
# and its programs told Zydra's terminal colours. false draws in the colours of
# the terminal you attach from. [theme] below goes over either.
# zydra_colors = {zydra_colors}

# Sources: other desktops zydra keeps connected beside the one it starts with.
# One shows at a time; Alt+Shift+D shows the next, and Sources in the Zydra
# menu (Alt+Shift+Z) lists them, with a dot for unread notifications. Each is
# a [[source]] table: kind is \"local\", \"own\" (a machine zydra ssh reaches)
# or \"cloud\"; host is [USER@]HOST, required for an own server, zydra.sh for
# the cloud when left out; port is optional; name is what the picker shows.
# [[source]]
# name = \"box\"
# kind = \"own\"
# host = \"box.lan\"

# The desktop's colours. It draws in the colours of the terminal you attach
# from, and tells its programs those. A colour set here, as \"#rrggbb\", takes
# the terminal's place. palette is the 16 ANSI colours in order; \"\" keeps the
# terminal's colour in that place.
[theme]
# foreground = \"#c0caf5\"
# background = \"#1a1b26\"
# palette = [\"#15161e\", \"#f7768e\", \"#9ece6a\", \"#e0af68\", \"#7aa2f7\", \"#bb9af7\", \"#7dcfff\", \"#a9b1d6\",
#            \"#414868\", \"#f7768e\", \"#9ece6a\", \"#e0af68\", \"#7aa2f7\", \"#bb9af7\", \"#7dcfff\", \"#c0caf5\"]

# The desktop's keys: each command and the keys that run it. A key holds Alt,
# Ctrl or Super, such as \"alt+h\", \"ctrl+alt+left\" or \"super+shift+t\"; []
# leaves a command without keys. The Keys page (Alt+/) edits these too.
[keys]
",
        layout = shown(Field::Layout),
        boxy = shown(Field::Boxy),
        cosmoja_v2 = shown(Field::CosmojaV2),
        wallpaper = shown(Field::Wallpaper),
        transparency = shown(Field::Transparency),
        frosted = shown(Field::Frosted),
        reduced_motion = shown(Field::ReducedMotion),
        restore = shown(Field::Restore),
        resume_commands = shown(Field::ResumeCommands),
        keep_text = shown(Field::KeepText),
        gui_apps = shown(Field::GuiApps),
        browser = shown(Field::Browser),
        pinned = shown(Field::Pinned),
        scrollback = shown(Field::Scrollback),
        update_check = shown(Field::UpdateCheck),
        telemetry = shown(Field::Telemetry),
        agent = shown(Field::Agent),
        side_width = shown(Field::SideWidth),
        hot_corner = shown(Field::HotCorner),
        side_chat_overlay = shown(Field::SideChatOverlay),
        zydra_colors = shown(Field::ZydraColors),
    );
    let width = Command::ALL.iter().map(|command| format!("{} = {}", command.name(), chord_list(&command.defaults()).to_string().trim()).len()).max().unwrap_or(0);
    for command in Command::ALL {
        let line = format!("{} = {}", command.name(), chord_list(&command.defaults()).to_string().trim());
        let _ = writeln!(text, "# {line:width$}  # {}", command.label());
    }
    text
}

/// The first run: the template, with what `local-settings.json` held if
/// the desktop had one (it goes once the new file is there).
fn first_run(path: &Path) -> Loaded {
    let dirs = private_dir(path);
    let legacy_path = dirs.config.join(LEGACY_FILE);
    let legacy: Option<Legacy> = fs::read(&legacy_path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let settings = legacy.as_ref().map(Legacy::settings).unwrap_or_default();
    let text = write_fields(&template(), &settings, &Settings::default().changed(&settings)).unwrap_or_else(|_| template());
    match dirs.create_private(path, text.as_bytes()) {
        // Another zydra wrote it first (the client's update check and the
        // server start together): its file is the one.
        Ok(false) => return load(path),
        Ok(true) => {
            if let Some(legacy) = legacy {
                if !legacy.app_use.is_empty() {
                    let _ = save_app_use(&dirs.config, &legacy.app_use);
                }
                let _ = fs::remove_file(&legacy_path);
            }
        }
        Err(error) => return Loaded { settings, warnings: vec![format!("cannot write {}: {error}", path.display())], broken: false },
    }
    Loaded { settings, warnings: Vec::new(), broken: false }
}

/// `local-settings.json`, as earlier versions wrote it.
#[derive(Deserialize)]
#[serde(default)]
struct Legacy {
    layout: LayoutMode,
    /// As 0.2 development builds wrote it.
    boxy: bool,
    wallpaper: String,
    glass: bool,
    transparency: u8,
    reduced_motion: bool,
    keys: BTreeMap<String, Vec<String>>,
    restore: bool,
    resume_commands: bool,
    /// "Keep terminal text", as 0.2 development builds wrote it.
    #[serde(rename = "scrollback")]
    keep_text: bool,
    pinned: Vec<String>,
    browser: String,
    gui_apps: bool,
    app_use: BTreeMap<String, AppUse>,
}

impl Default for Legacy {
    fn default() -> Self {
        let defaults = Settings::default();
        Self {
            layout: defaults.layout,
            boxy: defaults.boxy,
            wallpaper: defaults.wallpaper,
            glass: defaults.glass,
            transparency: defaults.transparency,
            reduced_motion: defaults.reduced_motion,
            keys: defaults.keys,
            restore: defaults.restore,
            resume_commands: defaults.resume_commands,
            keep_text: defaults.keep_text,
            pinned: defaults.pinned,
            browser: defaults.browser,
            gui_apps: defaults.gui_apps,
            app_use: BTreeMap::new(),
        }
    }
}

impl Legacy {
    fn settings(&self) -> Settings {
        Settings {
            layout: self.layout,
            boxy: self.boxy,
            cosmoja_v2: false,
            wallpaper: self.wallpaper.clone(),
            glass: self.glass,
            transparency: self.transparency.min(100),
            reduced_motion: self.reduced_motion,
            keys: Keymap::from_overrides(&self.keys).overrides(),
            restore: self.restore,
            resume_commands: self.resume_commands,
            keep_text: self.keep_text,
            pinned: self.pinned.clone(),
            browser: self.browser.clone(),
            gui_apps: self.gui_apps,
            ..Settings::default()
        }
    }
}

/// `zydra --print-config`: every setting as the desktop uses it, as TOML
/// the file takes: the wallpaper by its id, every command's keys. `start`
/// only where ZPKM is installed or the file changed it (see [`template`]).
pub fn effective(settings: &Settings) -> String {
    let mut document = DocumentMut::new();
    for field in Field::ALL {
        if field == Field::Start && settings.start == Start::default() && !zpkm_installed() {
            continue;
        }
        if let Some(value) = settings.value(field) {
            document.insert(field.name(), Item::Value(value));
        }
    }
    let wallpaper = settings.wallpaper_id();
    document.insert(Field::Wallpaper.name(), Item::Value(Value::from(if wallpaper.is_empty() { NO_WALLPAPER } else { wallpaper })));
    let mut theme = Table::new();
    if let Some(foreground) = settings.theme.foreground {
        theme.insert("foreground", Item::Value(Value::from(colour_text(foreground))));
    }
    if let Some(background) = settings.theme.background {
        theme.insert("background", Item::Value(Value::from(colour_text(background))));
    }
    if settings.theme.palette.iter().any(Option::is_some) {
        theme.insert("palette", Item::Value(Value::Array(settings.theme.palette.iter().map(|colour| colour.map(colour_text).unwrap_or_default()).collect())));
    }
    if theme.is_empty() {
        theme.decor_mut().set_suffix("\n# No colours of its own: the attached terminal's.");
    }
    document.insert(Field::Theme.name(), Item::Table(theme));
    let keymap = Keymap::from_overrides(&settings.keys);
    let mut keys = Table::new();
    for command in Command::ALL {
        keys.insert(command.name(), Item::Value(chord_list(keymap.chords(command))));
    }
    document.insert(Field::Keys.name(), Item::Table(keys));
    document.to_string()
}

// --- The launcher's counts -----------------------------------------------

/// How often an app was opened from the launcher, and when last (seconds
/// since 1970).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUse {
    pub count: u32,
    pub last: u64,
}

/// The launcher's counts in `config_dir`; none when unreadable.
pub fn load_app_use(config_dir: &Path) -> BTreeMap<String, AppUse> {
    fs::read(config_dir.join(APP_USE_FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

pub fn save_app_use(config_dir: &Path, uses: &BTreeMap<String, AppUse>) -> io::Result<()> {
    let dirs = Dirs { config: config_dir.to_path_buf() };
    let mut bytes = serde_json::to_vec_pretty(uses).map_err(io::Error::other)?;
    bytes.push(b'\n');
    dirs.write_private(&config_dir.join(APP_USE_FILE), &bytes)
}

#[cfg(test)]
mod tests;
