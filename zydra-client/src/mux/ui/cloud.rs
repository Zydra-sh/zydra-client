// SPDX-License-Identifier: AGPL-3.0-only
//! The one-line pointers to a cloud desktop, once per session for each
//! kind, when someone tries what the local desktop cannot do, and the
//! Cloud page's way to the user's browser. No timers, no pop-up at start.

use zydra_proto::scene::Notification;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unsupported {
    GuiApp,
    Rewind,
    PhonePairing,
    Ports,
    CloudRecipe,
}

impl Unsupported {
    const ALL: [Self; 5] = [Self::GuiApp, Self::Rewind, Self::PhonePairing, Self::Ports, Self::CloudRecipe];

    /// The pointer's one line.
    pub fn line(self) -> &'static str {
        match self {
            Self::GuiApp => "GUI apps open on a cloud desktop: Alt+M, Cloud",
            Self::Rewind => "Rewinding the whole desktop needs a cloud desktop: Alt+M, Cloud",
            Self::PhonePairing => "Open your desktop on a phone with a cloud desktop: Alt+M, Cloud",
            Self::Ports => "Publishing ports needs a cloud desktop: Alt+M, Cloud",
            Self::CloudRecipe => "Recipes run on a cloud desktop: Alt+M, Cloud",
        }
    }

    fn bit(self) -> u8 {
        1 << Self::ALL.iter().position(|kind| *kind == self).unwrap_or(0)
    }
}

/// Which kinds this session has shown.
#[derive(Clone, Debug, Default)]
pub struct CloudPointers {
    shown: u8,
    /// Notification ids, counting down from the top so they never meet
    /// the windows' own.
    next_id: u64,
}

impl CloudPointers {
    /// The pointer for `what`, or None when this session already showed it.
    pub fn take(&mut self, what: Unsupported) -> Option<Notification> {
        if self.shown & what.bit() != 0 {
            return None;
        }
        self.shown |= what.bit();
        self.next_id += 1;
        Some(Notification { id: u64::MAX - self.next_id, window: None, app: "Zydra".into(), title: String::new(), body: what.line().into() })
    }
}

/// Opens `url` in the user's browser (`open` on macOS, else `xdg-open`),
/// detached; the server calls it for [`super::Action::OpenUrl`]. Only
/// zydra.sh's own pages come here.
pub fn open_url(url: &str) -> std::io::Result<()> {
    if !url.starts_with("https://zydra.sh/") {
        return Err(std::io::Error::other(format!("not a zydra.sh page: {url}")));
    }
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let mut child = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    // Reaped in the background, so no zombie stays behind.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The most of one desktop entry read.
pub(super) const MAX_ENTRY_BYTES: u64 = 64 << 10;

/// Whether `command` starts a GUI app: its program is what a desktop entry
/// that does not run in a terminal (no `Terminal=true`) executes, in
/// `$XDG_DATA_HOME/applications` or an `$XDG_DATA_DIRS/*/applications`
/// (Linux, BSD). Such an app opens on the user's own screen, outside the
/// local desktop, so the server shows the GUI pointer once
/// ([`Unsupported::GuiApp`]). macOS has no such registry for commands:
/// always false there.
pub fn gui_program(command: &str) -> bool {
    let program = super::program_name(command);
    if program.is_empty() || cfg!(target_os = "macos") {
        return false;
    }
    application_dirs().iter().any(|dir| {
        let Ok(listing) = std::fs::read_dir(dir) else { return false };
        listing.flatten().filter(|entry| entry.path().extension().is_some_and(|extension| extension == "desktop")).any(|entry| {
            use std::io::Read;
            let mut text = String::new();
            let read = std::fs::File::open(entry.path()).and_then(|file| file.take(MAX_ENTRY_BYTES).read_to_string(&mut text));
            read.is_ok() && gui_entry_runs(&text, program)
        })
    })
}

/// The `applications` directories, user's first.
pub(super) fn application_dirs() -> Vec<std::path::PathBuf> {
    data_dirs().into_iter().map(|dir| dir.join("applications")).collect()
}

/// The XDG data directories, user's first (the base directory rules and
/// their defaults), then the Nix profiles a user installs apps into, in
/// NixOS's order (as the guest's launcher reads them): a desktop started
/// outside the user's graphical session may not have them in
/// `XDG_DATA_DIRS`. Each once.
pub(super) fn data_dirs() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let home = set("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    let mut dirs = Vec::new();
    match set("XDG_DATA_HOME") {
        Some(data) => dirs.push(PathBuf::from(data)),
        None => dirs.extend(home.as_ref().map(|home| home.join(".local/share"))),
    }
    let shared = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(std::env::split_paths(&shared).filter(|dir| dir.is_absolute()));
    if std::path::Path::new("/etc/NIXOS").exists() {
        if let Some(home) = &home {
            dirs.push(home.join(".nix-profile/share"));
            dirs.push(home.join(".local/state/nix/profile/share"));
        }
        if let Some(user) = set("USER").and_then(|user| user.into_string().ok()).filter(|user| !user.contains('/') && user != "." && user != "..") {
            dirs.push(PathBuf::from("/etc/profiles/per-user").join(user).join("share"));
        }
        dirs.push(PathBuf::from("/nix/var/nix/profiles/default/share"));
        dirs.push(PathBuf::from("/run/current-system/sw/share"));
    }
    let mut seen = std::collections::BTreeSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

/// Whether a desktop entry's text is an application that runs `program`
/// (its `Exec`'s first word past `env` and `NAME=value`, by file name)
/// outside a terminal.
fn gui_entry_runs(text: &str, program: &str) -> bool {
    let mut in_entry = false;
    let (mut exec, mut terminal, mut application) = (None, false, true);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| in_entry) else { continue };
        match key.trim() {
            "Exec" => exec = Some(value.trim().to_owned()),
            "Terminal" => terminal = value.trim().eq_ignore_ascii_case("true"),
            "Type" => application = value.trim() == "Application",
            _ => {}
        }
    }
    let Some(exec) = exec.filter(|_| application && !terminal) else { return false };
    let first = exec
        .split_whitespace()
        .map(|word| word.trim_matches('"'))
        .find(|word| *word != "env" && !(word.contains('=') && !word.starts_with('/')));
    first.is_some_and(|word| super::program_name(word) == program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_entry_outside_a_terminal_makes_its_program_a_gui_app() {
        let firefox = "[Desktop Entry]\nType=Application\nName=Firefox\nExec=/usr/bin/firefox %u\n\n[Desktop Action new-window]\nExec=other\n";
        assert!(gui_entry_runs(firefox, "firefox"));
        assert!(!gui_entry_runs(firefox, "other"), "only the [Desktop Entry] group counts");
        assert!(gui_entry_runs("[Desktop Entry]\nExec=env GDK_BACKEND=x11 \"gimp\" %F\n", "gimp"));
        assert!(!gui_entry_runs("[Desktop Entry]\nExec=htop\nTerminal=true\n", "htop"), "a terminal app is not a GUI app");
        assert!(!gui_entry_runs("[Desktop Entry]\nType=Link\nExec=firefox\n", "firefox"));
    }


    #[test]
    fn each_kind_shows_once_per_session() {
        let mut pointers = CloudPointers::default();
        let first = pointers.take(Unsupported::GuiApp).unwrap();
        assert_eq!(first.body, "GUI apps open on a cloud desktop: Alt+M, Cloud");
        assert_eq!(pointers.take(Unsupported::GuiApp), None);
        let rewind = pointers.take(Unsupported::Rewind).unwrap();
        assert_ne!(rewind.id, first.id);
        for kind in [Unsupported::PhonePairing, Unsupported::Ports, Unsupported::CloudRecipe] {
            assert!(pointers.take(kind).is_some(), "{kind:?}");
            assert_eq!(pointers.take(kind), None, "{kind:?}");
        }
        assert!(CloudPointers::default().take(Unsupported::GuiApp).is_some(), "a new session shows it again");
        assert!(open_url("https://example.com/").is_err());
    }
}
