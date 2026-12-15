// SPDX-License-Identifier: AGPL-3.0-only
//! The local settings file (`local-settings.json` in the client's config
//! directory): the layout, the look, key overrides as the guest saves them,
//! the dock's pinned commands, whether commands reopen after a restart, and
//! whether GUI apps open in tiles.
//! A missing or unreadable file reads as the defaults; it is written whole,
//! mode 0600.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zydra_layout::cosmoja::LayoutMode;
use zydra_proto::cosmoja::{Glass, WallpaperChoice};

use crate::config::Dirs;

/// The built-in wallpapers in the guest's order (its wallpaper package's
/// `index.json`): id and title. The client carries the pictures
/// (`wallpaper.rs`).
pub const WALLPAPERS: [(&str, &str); 6] =
    [("jacaranda", "Jacaranda"), ("lavender", "Lavender"), ("dunes", "Dunes"), ("grid", "Grid"), ("dusk", "Dusk"), ("contours", "Contours")];
/// `Settings::wallpaper` for the theme's plain background (the guest's
/// `NO_WALLPAPER`).
pub const NO_WALLPAPER: &str = "none";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub layout: LayoutMode,
    /// A built-in wallpaper's id, `none`, or empty for the default (the
    /// guest's `CosmojaLayout::wallpaper`).
    pub wallpaper: String,
    /// Frosted glass, under Transparency.
    pub glass: bool,
    /// How much of the wallpaper shows through the bars and title bars, in
    /// percent; 0 is solid (Transparency off).
    pub transparency: u8,
    pub reduced_motion: bool,
    /// Command name to chord texts, only the commands whose keys differ
    /// from the defaults (`Keymap::overrides`).
    pub keys: BTreeMap<String, Vec<String>>,
    /// "Reopen my commands after a restart".
    pub resume_commands: bool,
    /// Commands pinned to Cosmoja's dock, left to right.
    pub pinned: Vec<String>,
    /// The launcher's web browser as a command line, `{url}` where the
    /// address goes (else it goes last); empty picks the first known
    /// terminal browser on PATH (`browser::Browser::find`).
    pub browser: String,
    /// "GUI apps in tiles (preview)": GUI apps open in tiles by capture
    /// (`mux/capture`), as `ZYDRA_GUI=capture` turns them on.
    pub gui_apps: bool,
    /// The launcher's Apps rows opened, by app name: the most used and
    /// most recent come first when nothing is typed.
    pub app_use: BTreeMap<String, AppUse>,
}

/// How often an app was opened from the launcher, and when last (seconds
/// since 1970).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppUse {
    pub count: u32,
    pub last: u64,
}

impl Default for Settings {
    /// As a new guest workspace (`CosmojaLayout::fresh`): frosted glass,
    /// the default wallpaper, Tiling.
    fn default() -> Self {
        Self {
            layout: LayoutMode::Tiling,
            wallpaper: String::new(),
            glass: true,
            transparency: Self::TRANSPARENT,
            reduced_motion: false,
            keys: BTreeMap::new(),
            resume_commands: false,
            pinned: Vec::new(),
            browser: String::new(),
            gui_apps: false,
            app_use: BTreeMap::new(),
        }
    }
}

impl Settings {
    /// What the Transparency switch sets when it turns on.
    pub const TRANSPARENT: u8 = 30;
    const FILE: &str = "local-settings.json";

    /// The client's config directory; under `cfg(test)` the test thread's
    /// own once it set one (`tests::private_dir`).
    fn dirs() -> Option<Dirs> {
        #[cfg(test)]
        let test_dir = tests::DIR.with(|dir| dir.borrow().clone());
        #[cfg(not(test))]
        let test_dir: Option<PathBuf> = None;
        match test_dir {
            Some(config) => Some(Dirs { config }),
            None => Dirs::locate(),
        }
    }

    pub(super) fn path() -> Option<PathBuf> {
        Some(Self::dirs()?.config.join(Self::FILE))
    }

    /// The saved settings, or the defaults when there are none.
    pub fn load() -> Self {
        let Some(path) = Self::path() else { return Self::default() };
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                crate::session::log(format_args!("{}: {error}; the defaults instead", path.display()));
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dirs = Self::dirs().ok_or_else(|| std::io::Error::other("no config directory"))?;
        let mut bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        dirs.write_private(&dirs.config.join(Self::FILE), &bytes)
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

    /// The wallpaper as the wire names it: the chosen built-in one, the
    /// jacaranda photo by default, empty for none. An unknown id reads as
    /// the default.
    pub fn wallpaper_id(&self) -> &str {
        match self.wallpaper.as_str() {
            NO_WALLPAPER => "",
            chosen if WALLPAPERS.iter().any(|(id, _)| *id == chosen) => chosen,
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
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        /// This test thread's config directory, so tests never write the
        /// user's own settings.
        pub(super) static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Points this test thread's settings at a fresh directory of its own.
    pub(in crate::mux::ui) fn private_dir(name: &str) {
        let dir = std::env::temp_dir().join(format!("zydra-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        DIR.with(|cell| *cell.borrow_mut() = Some(dir));
    }

    #[test]
    fn settings_round_trip_through_json_and_missing_fields_default() {
        let settings = Settings {
            layout: LayoutMode::Cosmoja,
            wallpaper: "dunes".into(),
            glass: false,
            transparency: 0,
            reduced_motion: true,
            keys: BTreeMap::from([("menu".to_owned(), vec!["alt+n".to_owned()])]),
            resume_commands: true,
            pinned: vec!["htop".into()],
            browser: "carbonyl --zoom=80".into(),
            gui_apps: true,
            app_use: BTreeMap::from([("Firefox".to_owned(), AppUse { count: 2, last: 1_765_000_000 })]),
        };
        let text = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap(), settings);
        assert!(text.contains("\"layout\":\"cosmoja\""), "{text}");
        assert_eq!(serde_json::from_str::<Settings>("{\"glass\":false}").unwrap(), Settings { glass: false, ..Settings::default() });
        assert!(serde_json::from_str::<Settings>("[1]").is_err());
    }

    #[test]
    fn glass_and_wallpaper_read_as_the_guest_names_them() {
        let mut settings = Settings::default();
        assert_eq!((settings.glass_mode(), settings.wallpaper_id(), settings.wallpaper_title()), (Glass::Frosted, "jacaranda", "Jacaranda"));
        settings.glass = false;
        assert_eq!(settings.glass_mode(), Glass::Clear);
        settings.transparency = 0;
        assert_eq!(settings.glass_mode(), Glass::Solid);
        // The Wallpaper row walks the built-in set, then none, then round.
        let mut seen = Vec::new();
        for _ in 0..WALLPAPERS.len() + 1 {
            settings.next_wallpaper();
            seen.push(settings.wallpaper_id().to_owned());
        }
        assert_eq!(seen, ["lavender", "dunes", "grid", "dusk", "contours", "", "jacaranda"]);
        settings.wallpaper = "gone".into();
        assert_eq!(settings.wallpaper_id(), "jacaranda", "an unknown id reads as the default");
        assert_eq!(Settings::wallpapers().len(), WALLPAPERS.len());
    }

    #[test]
    fn save_writes_a_private_file_that_load_reads_back() {
        use std::os::unix::fs::PermissionsExt;
        private_dir("save");
        assert_eq!(Settings::load(), Settings::default(), "no file reads as the defaults");
        let settings = Settings { wallpaper: "dusk".into(), pinned: vec!["htop".into()], ..Settings::default() };
        settings.save().unwrap();
        assert_eq!(Settings::load(), settings);
        let path = Settings::path().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(Settings::load(), Settings::default(), "a broken file reads as the defaults");
    }
}
